use super::*;
use objc2::{class, runtime::ClassBuilder};

thread_local! { static RECEIVED: RefCell<Vec<String>> = RefCell::default(); }
fn received(message: String) { RECEIVED.with(|r| r.borrow_mut().push(message)); }
extern "C" fn got_frame(_: *mut AnyObject, _: Sel, rect: NSRect, display: Bool) {
    received(format!("frame {} {} {} {} {}", rect.origin.x, rect.origin.y, rect.size.width, rect.size.height, display.as_bool()));
}
extern "C" fn got_origin(_: *mut AnyObject, _: Sel, point: NSPoint) { received(format!("origin {} {}", point.x, point.y)); }
extern "C" fn got_size(_: *mut AnyObject, _: Sel, size: NSSize) { received(format!("size {} {}", size.width, size.height)); }
extern "C" fn got_level(_: *mut AnyObject, _: Sel, level: isize) { received(format!("level {level}")); }
extern "C" fn got_hit(_: *mut AnyObject, _: Sel, ignore: Bool) { received(format!("ignore {}", ignore.as_bool())); }
extern "C" fn got_live_resize(_: *mut AnyObject, _: Sel) -> Bool { Bool::YES }
extern "C" fn got_rect_to_screen(_: *mut AnyObject, _: Sel, rect: NSRect) -> NSRect {
    NSRect::new(NSPoint::new(rect.origin.x + 1000.0, rect.origin.y + 2000.0), rect.size)
}
extern "C" fn super_rect_to_screen(_: *mut AnyObject, _: Sel, rect: NSRect) -> NSRect {
    NSRect::new(NSPoint::new(rect.origin.x + 10.0, rect.origin.y + 20.0), rect.size)
}
extern "C" fn got_drag(_: *mut AnyObject, _: Sel, event: *mut AnyObject) { received(format!("panel-drag {event:p}")); }
extern "C" fn super_drag(_: *mut AnyObject, _: Sel, event: *mut AnyObject) { received(format!("super-drag {event:p}")); }

/// The trampolines on this architecture: each hands its own arguments and the sender's
/// return address to the Rust side. A wrong register would read garbage as the caller and
/// send the message on to the (uninitialized) window instead of the panel.
#[test]
fn trampolines_pass_the_arguments_and_the_sender() {
    use objc2::ClassType;
    let window_class = ClassBuilder::new(c"RuneBridgeTestWindow", NSWindow::class()).unwrap().register();
    assert!(install(window_class, NSWindow::class(), &window_forwards()));
    let mut panel_class = ClassBuilder::new(c"RuneBridgeTestPanel", class!(NSObject)).unwrap();
    // SAFETY: each test handler's C ABI matches the corresponding `NSWindow` selector.
    unsafe {
        panel_class.add_method(sel!(setFrame:display:), got_frame as extern "C" fn(*mut AnyObject, Sel, NSRect, Bool));
        panel_class.add_method(sel!(setFrameOrigin:), got_origin as extern "C" fn(*mut AnyObject, Sel, NSPoint));
        panel_class.add_method(sel!(setContentSize:), got_size as extern "C" fn(*mut AnyObject, Sel, NSSize));
        panel_class.add_method(sel!(setLevel:), got_level as extern "C" fn(*mut AnyObject, Sel, isize));
        panel_class.add_method(sel!(setIgnoresMouseEvents:), got_hit as extern "C" fn(*mut AnyObject, Sel, Bool));
        panel_class.add_method(sel!(inLiveResize), got_live_resize as extern "C" fn(*mut AnyObject, Sel) -> Bool);
    }
    let panel_class = panel_class.register();
    // A real NSWindow needs the window server, so the source is only allocated. All leak.
    // SAFETY: `window_class`, `panel_class`, and `NSObject` are registered ObjC classes whose `alloc`/`new` return valid instances.
    let (window, panel, view): (*mut AnyObject, *mut AnyObject, *mut AnyObject) = unsafe {
        (msg_send![window_class, alloc], msg_send![panel_class, new], msg_send![class!(NSObject), new])
    };
    WINDOWS.with(|w| w.borrow_mut().insert(window as usize, Source { view: view as usize, panel: panel as usize, ordinary: true }));
    // SAFETY: `window`, `panel`, and `view` are live ObjC instances registered in `WINDOWS`, and
    // every message and `NSInvocation` return buffer (`&mut foreign`) matches its selector's signature.
    unsafe {
        let content: *mut AnyObject = msg_send![window, contentView];
        assert_eq!(content, view, "Rune's call gets the moved view");
        // NSInvocation calls the method from CoreFoundation, as AppKit would.
        let signature: *mut AnyObject = msg_send![window, methodSignatureForSelector: sel!(contentView)];
        let invocation: *mut AnyObject = msg_send![class!(NSInvocation), invocationWithMethodSignature: signature];
        let _: () = msg_send![invocation, setSelector: sel!(contentView)];
        let _: () = msg_send![invocation, invokeWithTarget: window];
        let mut foreign: *mut AnyObject = view;
        let _: () = msg_send![invocation, getReturnValue: &mut foreign as *mut *mut AnyObject as *mut c_void];
        assert!(foreign.is_null(), "a framework's call gets the window's own, empty content");

        let live: Bool = msg_send![window, inLiveResize];
        assert!(live.as_bool(), "ordinary panel forwards inLiveResize");
        let _: () = msg_send![window, setFrame: NSRect::new(NSPoint::new(1.5, 2.5), NSSize::new(300.0, 200.0)), display: Bool::YES];
        let _: () = msg_send![window, setFrameOrigin: NSPoint::new(7.0, 8.0)];
        let _: () = msg_send![window, setContentSize: NSSize::new(40.0, 50.0)];
        let _: () = msg_send![window, setLevel: 3isize];
        let _: () = msg_send![window, setIgnoresMouseEvents: Bool::YES];
    }
    WINDOWS.with(|w| w.borrow_mut().remove(&(window as usize)));
    assert_eq!(RECEIVED.with(|r| r.take()), ["frame 1.5 2.5 300 200 true", "origin 7 8", "size 40 50", "level 3", "ignore true"]);
}

#[test]
fn perform_window_drag_forwards_to_ordinary_panel_from_rune_only() {
    use objc2::ClassType;
    RECEIVED.with(|r| r.borrow_mut().clear());
    let mut base_class = ClassBuilder::new(c"RuneBridgeDragBaseWindow", NSWindow::class()).unwrap();
    // SAFETY: signature matches `-[NSWindow performWindowDragWithEvent:]`.
    unsafe {
        base_class.add_method(
            sel!(performWindowDragWithEvent:),
            super_drag as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
        );
    }
    let base_class = base_class.register();
    let window_class = ClassBuilder::new(c"RuneBridgeDragWindow", base_class).unwrap().register();
    assert!(install(window_class, NSWindow::class(), &window_forwards()));
    let mut panel_class = ClassBuilder::new(c"RuneBridgeDragPanel", class!(NSObject)).unwrap();
    // SAFETY: signature matches `-[NSWindow performWindowDragWithEvent:]`.
    unsafe {
        panel_class.add_method(
            sel!(performWindowDragWithEvent:),
            got_drag as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
        );
    }
    let panel_class = panel_class.register();
    // SAFETY: registered ObjC classes whose `alloc`/`new` return valid instances.
    let (window, panel, view, event): (*mut AnyObject, *mut AnyObject, *mut AnyObject, *mut AnyObject) = unsafe {
        (
            msg_send![window_class, alloc],
            msg_send![panel_class, new],
            msg_send![class!(NSObject), new],
            msg_send![class!(NSObject), new],
        )
    };
    WINDOWS.with(|w| w.borrow_mut().insert(window as usize, Source { view: view as usize, panel: panel as usize, ordinary: true }));
    // SAFETY: `window`, `panel`, `view`, and `event` are live ObjC objects registered in `WINDOWS`,
    // and `NSInvocation` argument index 2 matches the single object parameter of `performWindowDragWithEvent:`.
    unsafe {
        let _: () = msg_send![window, performWindowDragWithEvent: event];
        assert_eq!(RECEIVED.with(|r| r.take()), [format!("panel-drag {event:p}")], "ordinary adopted panel receives window drag from Rune");

        // Foreign caller (CoreFoundation via NSInvocation) falls through to the source window.
        let signature: *mut AnyObject = msg_send![window, methodSignatureForSelector: sel!(performWindowDragWithEvent:)];
        let invocation: *mut AnyObject = msg_send![class!(NSInvocation), invocationWithMethodSignature: signature];
        let _: () = msg_send![invocation, setSelector: sel!(performWindowDragWithEvent:)];
        let mut arg = event;
        let _: () = msg_send![invocation, setArgument: &mut arg as *mut *mut AnyObject as *mut c_void, atIndex: 2isize];
        let _: () = msg_send![invocation, invokeWithTarget: window];
        assert_eq!(RECEIVED.with(|r| r.take()), [format!("super-drag {event:p}")], "foreign caller must not drag the adopted panel");

        // Overlay panels (ordinary: false) use Panel::drag_window() directly, not panel_bridge.
        WINDOWS.with(|w| w.borrow_mut().insert(window as usize, Source { view: view as usize, panel: panel as usize, ordinary: false }));
        let _: () = msg_send![window, performWindowDragWithEvent: event];
        assert_eq!(RECEIVED.with(|r| r.take()), [format!("super-drag {event:p}")], "overlay panel source window must not bridge performWindowDragWithEvent:");
    }
    WINDOWS.with(|w| w.borrow_mut().remove(&(window as usize)));
}

#[test]
fn convert_rect_to_screen_forwards_for_overlay_and_ordinary_panels() {
    use objc2::ClassType;
    let mut base_class = ClassBuilder::new(c"RuneBridgeRectBaseWindow", NSWindow::class()).unwrap();
    // SAFETY: signature matches `-[NSWindow convertRectToScreen:]`.
    unsafe {
        base_class.add_method(
            sel!(convertRectToScreen:),
            super_rect_to_screen as extern "C" fn(*mut AnyObject, Sel, NSRect) -> NSRect,
        );
    }
    let base_class = base_class.register();
    let window_class = ClassBuilder::new(c"RuneBridgeRectWindow", base_class).unwrap().register();
    assert!(install(window_class, NSWindow::class(), &window_forwards()));
    let mut panel_class = ClassBuilder::new(c"RuneBridgeRectPanel", class!(NSObject)).unwrap();
    // SAFETY: signature matches `-[NSWindow convertRectToScreen:]`.
    unsafe {
        panel_class.add_method(
            sel!(convertRectToScreen:),
            got_rect_to_screen as extern "C" fn(*mut AnyObject, Sel, NSRect) -> NSRect,
        );
    }
    let panel_class = panel_class.register();
    // SAFETY: registered ObjC classes whose `alloc`/`new` return valid instances.
    let (window, panel, view): (*mut AnyObject, *mut AnyObject, *mut AnyObject) = unsafe {
        (
            msg_send![window_class, alloc],
            msg_send![panel_class, new],
            msg_send![class!(NSObject), new],
        )
    };
    let caret = NSRect::new(NSPoint::new(54.0, 17.0), NSSize::new(2.0, 30.0));
    let from_super = NSRect::new(NSPoint::new(64.0, 37.0), NSSize::new(2.0, 30.0));
    let from_panel = NSRect::new(NSPoint::new(1054.0, 2017.0), NSSize::new(2.0, 30.0));
    // SAFETY: `window` and `panel` are live ObjC instances whose `convertRectToScreen:` IMPs
    // match `NSRect -> NSRect`.
    unsafe {
        let unbridged: NSRect = msg_send![window, convertRectToScreen: caret];
        assert_eq!(unbridged, from_super, "unbridged window falls back to super");

        WINDOWS.with(|w| w.borrow_mut().insert(window as usize, Source { view: view as usize, panel: panel as usize, ordinary: false }));
        let overlay: NSRect = msg_send![window, convertRectToScreen: caret];
        assert_eq!(overlay, from_panel, "overlay panel forwards convertRectToScreen: to the panel");

        WINDOWS.with(|w| w.borrow_mut().insert(window as usize, Source { view: view as usize, panel: panel as usize, ordinary: true }));
        let ordinary: NSRect = msg_send![window, convertRectToScreen: caret];
        assert_eq!(ordinary, from_panel, "ordinary adopted panel forwards convertRectToScreen: to the panel");

        WINDOWS.with(|w| w.borrow_mut().remove(&(window as usize)));
        let restored: NSRect = msg_send![window, convertRectToScreen: caret];
        assert_eq!(restored, from_super, "removed window falls back to super");
    }
}
