//! Main-thread AppKit check of menu key equivalents, without a window or an event loop: what
//! each item holds, what it shows, and that the key typing its character fires it on the
//! machine's own layout. Key events are built from key codes and handed to the menu, never
//! posted.
#[allow(dead_code)]
#[path = "../../src/native_menu/key_equivalent.rs"]
mod key_equivalent;
use rune::Shortcut;

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod target {
    use rune_objc::app_kit::NSMenuItem;
    use rune_objc::{AnyObject, Class, Imp, Retained, Sel, class, msg_send, register_once, sel};
    use std::cell::RefCell;
    use std::sync::OnceLock;

    thread_local! { pub static HITS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) }; }
    static CLASS: OnceLock<&'static Class> = OnceLock::new();

    unsafe extern "C-unwind" fn hit(_this: *mut AnyObject, _cmd: Sel, sender: *mut NSMenuItem) {
        // SAFETY: AppKit invokes `hit:` on the main thread with the live `NSMenuItem` sender.
        let title = unsafe { &*sender }.title().to_string();
        HITS.with(|hits| hits.borrow_mut().push(title));
    }

    pub fn new() -> Retained<AnyObject> {
        let cls = register_once(&CLASS, class!(NSObject), c"RuneKeyEquivalentTestTarget", |builder| {
            // SAFETY: `hit` matches `void (*)(id, SEL, id)` (`v@:@`) for `hit:`.
            unsafe {
                let imp = std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSMenuItem), Imp>(hit);
                assert!(builder.add_method(sel!(hit:), imp, c"v@:@"));
            }
        });
        // SAFETY: `cls` is a registered `NSObject` subclass; `alloc`/`init` returns a `+1` instance.
        let raw: *mut AnyObject = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, init]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("Target alloc/init returned NULL")
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(crate) mod cg {
    use std::ffi::c_void;
    #[repr(C)]
    pub struct CGEvent { _private: [u8; 0] }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        pub fn CGEventCreateKeyboardEvent(source: *const c_void, key: u16, down: bool) -> *mut CGEvent;
        pub fn CGEventSetFlags(event: *mut CGEvent, flags: u64);
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" { pub fn CFRelease(value: *const c_void); }
}

#[allow(unsafe_code)]
pub fn main() {
    use key_equivalent::{COMMAND, CONTROL, KeyEquivalent, OPTION, SHIFT, set_key_equivalent};
    use rune_objc::app_kit::{NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventModifierFlags, NSMenu, NSMenuItem};
    use rune_objc::foundation::NSThread;
    use rune_objc::{AnyObject, BOOL, NSString, Retained, class, from_objc_bool, msg_send, sel};
    assert!(NSThread::is_main_thread(), "must run on the main thread");
    // SAFETY: verified above to run on the macOS main thread.
    let app = unsafe { NSApplication::shared_application() };
    app.set_activation_policy(NSApplicationActivationPolicy::Accessory);

    // A key-down from a key code under `flags`, its characters from the current layout.
    let event = |code: u16, flags: usize| -> Retained<NSEvent> {
        // SAFETY: the CGEvent is created, converted (`eventWithCGEvent:` returns a `+0` autoreleased `NSEvent`), retained, and released.
        unsafe {
            let cg = cg::CGEventCreateKeyboardEvent(std::ptr::null(), code, true);
            assert!(!cg.is_null());
            cg::CGEventSetFlags(cg, flags as u64);
            let raw: *mut NSEvent = msg_send![class!(NSEvent), eventWithCGEvent: cg];
            cg::CFRelease(cg.cast());
            Retained::retain_raw(raw).unwrap()
        }
    };
    // The key code that types `c` under ⌘ on this machine's layout, if any.
    let code_typing = |c: &str| (0..128u16).find(|&code| event(code, COMMAND).characters_ignoring_modifiers()
        .is_some_and(|s| s.to_string() == c));

    let target = target::new();
    let cases: [(&str, &str, usize); 8] = [
        ("cmd+b", "b", COMMAND), ("cmd+=", "=", COMMAND), ("ctrl+cmd+f", "f", CONTROL | COMMAND),
        ("cmd+shift+z", "z", SHIFT | COMMAND), ("alt+cmd+k", "k", OPTION | COMMAND),
        ("cmd+left", "\u{f702}", COMMAND), ("f5", "\u{f708}", 0), ("cmd+backspace", "\u{8}", COMMAND),
    ];
    // SAFETY: this dedicated main-thread process owns every menu. It never opens a window or
    // activates; the only action the menu sends is the test target's `hit:`.
    unsafe {
        let root = NSMenu::new();
        let view = NSMenu::with_title(&NSString::from_str("View"));
        let top = NSMenuItem::new();
        top.set_title(&NSString::from_str("View"));
        top.set_submenu(Some(&view));
        root.add_item(&top);
        let mut items = Vec::new();
        for (accelerator, _, _) in cases {
            let item = NSMenuItem::with_title_action_key_equivalent(&NSString::from_str(accelerator),
                Some(sel!(hit:)), &NSString::from_str(""));
            item.set_target(Some(&target));
            // TODO(rune-objc): pass `&item` directly once `crates/rune/src/native_menu/key_equivalent.rs` migrates to `rune_objc`.
            let objc2_item = &*item.as_ptr().cast::<objc2_app_kit::NSMenuItem>();
            set_key_equivalent(objc2_item, Some(&accelerator.parse::<Shortcut>().unwrap()));
            view.add_item(&item);
            items.push(item);
        }
        app.set_main_menu(Some(&root));

        for ((accelerator, key, mask), item) in cases.iter().zip(&items) {
            assert_eq!(KeyEquivalent::new(&accelerator.parse().unwrap()), KeyEquivalent { key: key.to_string(), mask: *mask });
            assert_eq!(item.key_equivalent().to_string(), *key, "{accelerator}");
            let item_mask: NSEventModifierFlags = msg_send![item, keyEquivalentModifierMask];
            assert_eq!(item_mask.0, *mask, "{accelerator}");
        }
        // What the menu draws, as accessibility reads it: ⌃⌘F is Control (4) with Command and
        // a plain F, not the Globe key (16).
        let ax = |item: &NSMenuItem, attribute: &str| -> Option<String> {
            let value: *mut AnyObject = msg_send![item, accessibilityAttributeValue: NSString::from_str(attribute).as_objc_ptr()];
            if value.is_null() { return None; }
            let desc: *const AnyObject = msg_send![value, description];
            NSString::retain_ptr(desc).map(|d| d.to_string())
        };
        assert_eq!(ax(&items[0], "AXMenuItemCmdChar").as_deref(), Some("B"));
        assert_eq!(ax(&items[2], "AXMenuItemCmdChar").as_deref(), Some("F"));
        assert_eq!(ax(&items[2], "AXMenuItemCmdModifiers").as_deref(), Some("4"));

        // The key that types each character here fires its item, wherever that key sits.
        let fires = |code: u16, flags: usize| {
            target::HITS.with(|hits| hits.borrow_mut().clear());
            let ev = event(code, flags);
            let handled: BOOL = msg_send![&root, performKeyEquivalent: ev.as_ptr()];
            let hits = target::HITS.with(|hits| hits.borrow().clone());
            from_objc_bool(handled).then(|| hits.join(","))
        };
        for (accelerator, key, mask) in [("cmd+b", "b", COMMAND), ("cmd+=", "=", COMMAND), ("ctrl+cmd+f", "f", CONTROL | COMMAND),
            ("cmd+shift+z", "z", SHIFT | COMMAND)] {
            let Some(code) = code_typing(key) else { println!("SKIP: no key types {key:?} under ⌘ here"); continue };
            assert_eq!(fires(code, mask).as_deref(), Some(accelerator), "{accelerator} from key code {code}");
        }
        // QWERTY's B position fires ⌘B only where it types "b" (on Dvorak it types "x").
        const QWERTY_B: u16 = 11;
        let b_here = code_typing("b") == Some(QWERTY_B);
        assert_eq!(fires(QWERTY_B, COMMAND).is_some(), b_here);
        println!("PASS: key equivalents hold the accelerators' characters; QWERTY B types b here: {b_here}");
    }
}
