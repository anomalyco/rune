//! macOS native dispatch profile: cargo run -p rune --profile perf --example menu_repeat_profile
//! Opens a small window, injects held Option-Down, reports dispatch latency, then exits.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use rune::{App, AppHandle, AppSpec, Key, KeyEvent, MenuItem, Tx, text};
    use rune_objc::app_kit::{NSApplication, NSEvent, NSEventModifierFlags, NSEventType};
    use rune_objc::foundation::NSThread;
    use rune_objc::{
        AnyObject, NO, NSPoint, NSString, RcBlock, Retained, autoreleasepool, class, msg_send,
        objc_bool,
    };

    #[derive(Default)]
    struct State { keys: usize, repeats: usize, menu: usize }

    fn key(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
        if event.key != Key::Down || !event.mods.alt { return false; }
        s.keys += 1;
        s.repeats += usize::from(tx.key_repeat());
        true
    }

    fn later(f: impl Fn() + 'static) {
        let block = RcBlock::new(move |_: *mut AnyObject| f());
        // SAFETY: installed on the main run loop. NSTimer retains the copied block until firing
        // and the run loop retains the returned autoreleased timer.
        unsafe {
            let _timer: *mut AnyObject = msg_send![class!(NSTimer),
                scheduledTimerWithTimeInterval: 0.5f64, repeats: NO, block: block.as_ptr()];
        }
    }

    fn profile(handle: AppHandle<State>) {
        assert!(NSThread::is_main_thread(), "must run on the main thread");
        // A main-run-loop timer with retained AppKit window/events.
        autoreleasepool(|| {
            // SAFETY: verified above to run on the macOS main thread.
            let app = unsafe { NSApplication::shared_application() };
            let window = app.key_window().expect("profile window");
            let chars = NSString::from_str("\u{f701}");
            let mut samples = Vec::new();
            for i in 0..30 {
                // SAFETY: arguments match `+[NSEvent keyEventWithType:...]`; returns a `+0` autoreleased `NSEvent *`.
                let event: Retained<NSEvent> = unsafe {
                    let raw: *mut NSEvent = msg_send![
                        class!(NSEvent),
                        keyEventWithType: NSEventType::KeyDown,
                        location: NSPoint::new(0.0, 0.0),
                        modifierFlags: NSEventModifierFlags::Option,
                        timestamp: 0.0f64,
                        windowNumber: window.window_number(),
                        context: std::ptr::null::<AnyObject>(),
                        characters: chars.as_objc_ptr(),
                        charactersIgnoringModifiers: chars.as_objc_ptr(),
                        isARepeat: objc_bool(i > 0),
                        keyCode: 125u16
                    ];
                    Retained::retain_raw(raw).expect("NSEvent.keyEventWithType: returned NULL")
                };
                let start = rune::time::now();
                app.send_event(&event);
                samples.push(start.elapsed().as_secs_f64() * 1000.0);
            }
            println!("native_dispatch_ms={samples:?}");
        });
        later(move || {
            let quit = handle.clone();
            handle.update(move |s, _| {
                println!("keys={} repeats={} menu={}", s.keys, s.repeats, s.menu);
                assert_eq!((s.keys, s.repeats, s.menu), (30, 29, 0));
                quit.quit();
            });
        });
    }

    pub fn run() {
        let mut spec = AppSpec::new("Menu repeat profile", (400.0, 200.0), State::default,
            |s, _| text(format!("Navigation presses: {}", s.keys)));
        spec.on_key = Some(key);
        let app = App::new(spec)
            .menu_item(MenuItem::new("Next session", |s: &mut State, _| s.menu += 1)
                .menu("Go").key_equivalent("alt+down".parse().unwrap()).keys_first());
        let handle = app.handle();
        app.on_ready(move |_| {
            let handle = handle.clone();
            later(move || profile(handle.clone()));
        }).run();
    }
}

fn main() {
    #[cfg(target_os = "macos")]
    macos::run();
}
