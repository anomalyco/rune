//! macOS native dispatch profile: cargo run -p rune --profile perf --example menu_repeat_profile
//! Opens a small window, injects held Option-Down, reports dispatch latency, then exits.
#[cfg(target_os = "macos")]
mod macos {
    use rune::{App, AppHandle, AppSpec, Key, KeyEvent, MenuItem, Tx, text};
    use objc2::{MainThreadMarker, class, msg_send, rc::Retained, runtime::AnyObject};
    use objc2_app_kit::{NSApplication, NSEvent, NSEventModifierFlags, NSEventType};
    use objc2_foundation::{NSPoint, NSString};

    #[derive(Default)]
    struct State { keys: usize, repeats: usize, menu: usize }

    fn key(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
        if event.key != Key::Down || !event.mods.alt { return false; }
        s.keys += 1;
        s.repeats += usize::from(tx.key_repeat());
        true
    }

    #[allow(unsafe_code)]
    fn later(f: impl Fn() + 'static) {
        let block = block2::RcBlock::new(move |_: *mut AnyObject| f());
        // SAFETY: installed on the main run loop. NSTimer retains the copied block until firing.
        unsafe {
            let _: Retained<AnyObject> = msg_send![class!(NSTimer),
                scheduledTimerWithTimeInterval: 0.5f64, repeats: false, block: &*block];
        }
    }

    fn profile(handle: AppHandle<State>) {
        // A main-run-loop timer with retained AppKit window/events.
        {
            let app = NSApplication::sharedApplication(MainThreadMarker::new().unwrap());
            let window = app.keyWindow().expect("profile window");
            let chars = NSString::from_str("\u{f701}");
            let mut samples = Vec::new();
            for i in 0..30 {
                let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                    NSEventType::KeyDown, NSPoint::new(0.0, 0.0), NSEventModifierFlags::Option,
                    0.0, window.windowNumber(), None, &chars, &chars, i > 0, 125,
                ).unwrap();
                let start = std::time::Instant::now();
                app.sendEvent(&event);
                samples.push(start.elapsed().as_secs_f64() * 1000.0);
            }
            println!("native_dispatch_ms={samples:?}");
        }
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
