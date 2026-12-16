//! macOS titlebar behaviour: drag regions, the full-screen watch, the titlebar inset and the
//! double-click action.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_void};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::OnceLock;

use rune_objc::app_kit::{NSApplication, NSView, NSWindow, NSWindowButton, NSWindowStyleMask};
use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread, NSUserDefaults};
use rune_objc::{
    AnyObject, BOOL, CGFloat, Class, ClassBuilder, Imp, NSRect, NSString, ObjcObject, RcBlock,
    Retained, Sel, Weak, autoreleasepool, class, from_objc_bool, lookup_class, msg_send, sel,
};
use winit::platform::macos::WindowExtMacOS;
use winit::window::Window;
use crate::platform::macos::is_panel;

// TODO(rune-objc): import directly from `crate::platform::macos` once it migrates off `objc2`.
fn ns_window(window: &Window) -> Option<Retained<NSWindow>> {
    let raw = objc2::rc::Retained::into_raw(crate::platform::macos::ns_window(window)?);
    // SAFETY: `into_raw` transfers one owned `+1` retain count on a live `NSWindow` to `Retained`.
    unsafe { Retained::from_retained(raw.cast()) }
}

// TODO(rune-objc): import directly from `crate::platform::macos` once it migrates off `objc2`.
fn content_view(window: &Window) -> Option<Retained<NSView>> {
    let raw = objc2::rc::Retained::into_raw(crate::platform::macos::content_view(window)?);
    // SAFETY: `into_raw` transfers one owned `+1` retain count on a live `NSView` to `Retained`.
    unsafe { Retained::from_retained(raw.cast()) }
}

// TODO(rune-objc): import directly from `crate::platform::macos` once it migrates off `objc2`.
fn is_panel_object(window: &AnyObject) -> bool {
    // SAFETY: `window` is a live ObjC instance borrowed (`+0`) for the call; both `AnyObject`
    // wrappers are align-1 opaque `#[repr(C)]` types.
    let raw = unsafe { &*std::ptr::from_ref(window).cast::<objc2::runtime::AnyObject>() };
    crate::platform::macos::is_panel_object(raw)
}

fn window_content_layout_rect(win: &NSWindow) -> NSRect {
    // SAFETY: `win` is a live `NSWindow` on the main thread; `contentLayoutRect` returns `NSRect`.
    unsafe { msg_send![win.as_objc_ptr(), contentLayoutRect] }
}

fn view_is_hidden_or_has_hidden_ancestor(view: &NSView) -> bool {
    // SAFETY: `view` is a live `NSView` on the main thread; `isHiddenOrHasHiddenAncestor` returns `BOOL`.
    let hidden: BOOL = unsafe { msg_send![view.as_objc_ptr(), isHiddenOrHasHiddenAncestor] };
    from_objc_bool(hidden)
}

#[cfg(test)]
#[path = "mac_tests.rs"]
mod tests;

/// The content view stops AppKit from moving the window when the titlebar band is pressed;
/// only `.window_drag()` regions move it. Handled directly by `RuneView::mouseDownCanMoveWindow`
/// without dynamic Obj-C subclassing.
pub fn own_window_dragging(window: &Window) {
    let Some(win) = ns_window(window) else { return };
    let panel = is_panel_object(win.as_any_object());
    let mask = win.style_mask();
    let full_size = mask.contains(NSWindowStyleMask::FullSizeContentView);
    let borderless = !mask.contains(NSWindowStyleMask::Titled);
    let chrome = crate::Chrome { full_size_content: full_size, drag_regions: true, ..crate::Chrome::DEFAULT };
    if !super::uses_drag_regions(chrome, borderless, panel) { return; }
    window.set_mouse_down_can_move_window(false);
}

/// Whether AppKit's `NSWindowStyleMask::FullScreen` bit is set on `window`.
pub fn style_mask_full_screen(window: &Window) -> bool {
    ns_window(window).is_some_and(|w| w.style_mask().contains(NSWindowStyleMask::FullScreen))
}

/// Initial full-screen transition state for a freshly attached macOS window. Adopted panels stay
/// `Windowed`.
pub(in crate::window) fn initial_full_screen_state(window: &Window) -> super::full_screen::State {
    if is_panel(window) {
        return super::full_screen::State::Windowed;
    }
    super::full_screen::State::from_os(window.fullscreen().is_some(), style_mask_full_screen(window))
}

#[derive(Default)]
struct TitlebarObservers {
    window_ptr: usize,
    container_ptr: usize,
    tokens: Vec<Retained<AnyObject>>,
}

fn remove_notification_observers(tokens: &[Retained<AnyObject>]) {
    if tokens.is_empty() || lookup_class(c"NSNotificationCenter").is_none() { return; }
    autoreleasepool(|| {
        let center = NSNotificationCenter::default_center();
        for token in tokens {
            center.remove_observer(token);
        }
    });
}

unsafe fn add_notification_observer(
    name: &str,
    object: &AnyObject,
    handler: impl Fn() + 'static,
) -> Option<Retained<AnyObject>> {
    lookup_class(c"NSNotificationCenter")?;
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(&handler)));
    });
    let name = NSString::from_str(name);
    autoreleasepool(|| {
        let center = NSNotificationCenter::default_center();
        // SAFETY: caller guarantees main thread and live `object`; `handler` is `'static` and
        // catches panics before unwinding across ObjC. `add_observer_for_name` copies `block` and
        // retains the returned observer token until passed to `remove_observer`.
        Some(unsafe { center.add_observer_for_name(Some(&name), Some(object), None, &block) })
    })
}

struct KvoCallback {
    thread: std::thread::ThreadId,
    state: Rc<Cell<super::full_screen::State>>,
    changed: Rc<Cell<bool>>,
    on_redraw: Rc<dyn Fn()>,
}

unsafe extern "C-unwind" fn content_layout_kvo_changed(
    _: *mut AnyObject,
    _: Sel,
    _key: *mut AnyObject,
    _object: *mut AnyObject,
    _change: *mut AnyObject,
    context: *mut c_void,
) {
    if context.is_null() {
        return;
    }
    drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `context` was created via `Box::into_raw` in `ContentLayoutKvo::new` and
        // stays valid until `ContentLayoutKvo::drop` removes this observer before freeing it.
        // `thread` is immutable after creation, so checking it guards access to the `!Send` `Rc`s.
        let cb = unsafe { &*(context.cast::<KvoCallback>()) };
        if std::thread::current().id() != cb.thread {
            return;
        }
        if cb.state.get() == super::full_screen::State::FullScreen {
            cb.changed.set(true);
            (cb.on_redraw)();
        }
    })));
}

fn content_layout_kvo_observer() -> Option<Retained<AnyObject>> {
    static CLASS: OnceLock<Option<&'static Class>> = OnceLock::new();
    let Some(class) = *CLASS.get_or_init(|| {
        const NAME: &CStr = c"RuneContentLayoutKvoObserver";
        lookup_class(NAME).or_else(|| {
            let mut builder = ClassBuilder::new(lookup_class(c"NSObject")?, NAME)?;
            type KvoFn = unsafe extern "C-unwind" fn(
                *mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject, *mut c_void,
            );
            // SAFETY: `content_layout_kvo_changed` is a `"C-unwind"` fn matching `KvoFn` and
            // `observeValueForKeyPath:ofObject:change:context:` (`v@:@@@^v`).
            let imp = unsafe { std::mem::transmute::<KvoFn, Imp>(content_layout_kvo_changed) };
            // SAFETY: `imp` and encoding `v@:@@@^v` match the KVO observer selector.
            let added = unsafe {
                builder.add_method(
                    sel!(observeValueForKeyPath:ofObject:change:context:),
                    imp,
                    c"v@:@@@^v",
                )
            };
            added.then(|| builder.register())
        })
    }) else {
        return None;
    };
    // SAFETY: `new` on our `NSObject` subclass returns a `+1` retained instance.
    let raw: *mut AnyObject = unsafe { msg_send![class, new] };
    // SAFETY: `raw` is `+1` retained per the `new` method family.
    unsafe { Retained::from_retained(raw) }
}

struct ContentLayoutKvo<T: ObjcObject = NSWindow> {
    target: Weak<T>,
    key_path: NSString,
    observer: Retained<AnyObject>,
    context: *mut KvoCallback,
}

impl<T: ObjcObject> ContentLayoutKvo<T> {
    /// Registers a KVO observer on `target` for `key_path` that marks `changed` and invokes
    /// `on_redraw` while `state` is `State::FullScreen`.
    unsafe fn new(
        target: &Retained<T>,
        key_path: &str,
        state: Rc<Cell<super::full_screen::State>>,
        changed: Rc<Cell<bool>>,
        on_redraw: Rc<dyn Fn()>,
    ) -> Option<Self> {
        let observer = content_layout_kvo_observer()?;
        let key_path = NSString::from_str(key_path);
        let context = Box::into_raw(Box::new(KvoCallback { thread: std::thread::current().id(), state, changed, on_redraw }));
        // SAFETY: `target` is a live KVO-compliant ObjC object on the main thread; `Drop`
        // removes this observer with the matching `key_path` and `context` before freeing it.
        unsafe {
            let (): () = msg_send![
                target,
                addObserver: observer.as_ptr(),
                forKeyPath: key_path.as_objc_ptr(),
                options: 0usize,
                context: context.cast::<c_void>()
            ];
        }
        Some(Self { target: Weak::from_retained(target), key_path, observer, context })
    }
}

impl<T: ObjcObject> Drop for ContentLayoutKvo<T> {
    fn drop(&mut self) {
        if let Some(target) = self.target.load() {
            // SAFETY: removes the exact observer and context registered in `new`.
            unsafe {
                let (): () = msg_send![
                    &target,
                    removeObserver: self.observer.as_ptr(),
                    forKeyPath: self.key_path.as_objc_ptr(),
                    context: self.context.cast::<c_void>()
                ];
            }
        }
        // SAFETY: observer has been removed (or `target` was already deallocated), so no
        // further KVO callbacks can dereference `self.context`.
        unsafe { drop(Box::from_raw(self.context)); }
    }
}

/// AppKit's detached full-screen titlebar window (holding the window's standard buttons in native
/// full screen) and its titlebar container view, when currently detached from `win`.
fn detached_titlebar_parts(win: &NSWindow) -> Option<(Retained<NSWindow>, Option<Retained<NSView>>)> {
    let close = win.standard_window_button(NSWindowButton::CloseButton)?;
    let tb_win = close.window()?;
    if std::ptr::eq(tb_win.as_ptr(), win.as_ptr()) {
        return None;
    }
    let container = close.superview().and_then(|parent| {
        parent
            .superview()
            .filter(|grandparent| {
                grandparent.window().is_some_and(|w| std::ptr::eq(w.as_ptr(), tb_win.as_ptr()))
            })
            .or(Some(parent))
    });
    Some((tb_win, container))
}

fn clear_titlebar_observers(slot: &RefCell<TitlebarObservers>) {
    let old = {
        let mut guard = slot.borrow_mut();
        guard.window_ptr = 0;
        guard.container_ptr = 0;
        std::mem::take(&mut guard.tokens)
    };
    remove_notification_observers(&old);
}

fn attach_titlebar_observers(
    slot: &RefCell<TitlebarObservers>,
    tb_win: &AnyObject,
    container: Option<&AnyObject>,
    state: &Rc<Cell<super::full_screen::State>>,
    changed: &Rc<Cell<bool>>,
    on_redraw: &Rc<dyn Fn()>,
) {
    let win_ptr = tb_win as *const AnyObject as usize;
    let container_ptr = container.map_or(0, |c| c as *const AnyObject as usize);
    {
        let guard = slot.borrow();
        if guard.window_ptr == win_ptr && guard.container_ptr == container_ptr && !guard.tokens.is_empty() {
            return;
        }
    }
    clear_titlebar_observers(slot);

    let mut tokens = Vec::with_capacity(4);
    let register = |name: &str, object: &AnyObject| {
        let state = state.clone();
        let changed = changed.clone();
        let on_redraw = on_redraw.clone();
        // SAFETY: main thread; tokens are removed in `clear_titlebar_observers` and `Drop`.
        unsafe {
            add_notification_observer(name, object, move || {
                if state.get() == super::full_screen::State::FullScreen {
                    changed.set(true);
                    on_redraw();
                }
            })
        }
    };
    for name in [
        "NSWindowDidMoveNotification",
        "NSWindowDidResizeNotification",
        "NSWindowDidChangeOcclusionStateNotification",
    ] {
        if let Some(token) = register(name, tb_win) {
            tokens.push(token);
        }
    }
    if let Some(container) = container
        && let Some(token) = register("NSViewFrameDidChangeNotification", container)
    {
        tokens.push(token);
    }
    let mut guard = slot.borrow_mut();
    guard.window_ptr = win_ptr;
    guard.container_ptr = container_ptr;
    guard.tokens = tokens;
}

fn sync_titlebar_observers_for_window(
    win: &NSWindow,
    slot: &RefCell<TitlebarObservers>,
    state: &Rc<Cell<super::full_screen::State>>,
    changed: &Rc<Cell<bool>>,
    on_redraw: &Rc<dyn Fn()>,
) {
    if state.get() != super::full_screen::State::FullScreen {
        clear_titlebar_observers(slot);
        return;
    }
    let Some((tb_win, container)) = detached_titlebar_parts(win) else {
        clear_titlebar_observers(slot);
        return;
    };
    attach_titlebar_observers(
        slot,
        tb_win.as_any_object(),
        container.as_deref().map(NSView::as_any_object),
        state,
        changed,
        on_redraw,
    );
}

/// Tracks a macOS window's native full-screen transition through AppKit's four public
/// notifications (`WillEnter`, `DidEnter`, `WillExit`, `DidExit`) in an explicit state
/// machine (`super::full_screen`), plus live full-screen menu bar / titlebar reveal via the
/// detached full-screen titlebar window's frame/occlusion notifications and KVO on
/// `NSWindow.contentLayoutRect`. Marks the watch changed and requests a redraw on each change
/// so `Cx::is_full_screen()`, `Cx::titlebar_inset()`, `Cx::chrome_insets()`, and
/// `Cx::full_screen_top_inset()` stay in lockstep with AppKit.
pub(in crate::window) struct FullScreenWatch {
    observers: Vec<Retained<AnyObject>>,
    window: Option<Weak<NSWindow>>,
    titlebar: Rc<RefCell<TitlebarObservers>>,
    _content_layout_kvo: Option<ContentLayoutKvo<NSWindow>>,
    state: Rc<Cell<super::full_screen::State>>,
    changed: Rc<Cell<bool>>,
    on_redraw: Rc<dyn Fn()>,
}

impl FullScreenWatch {
    pub(in crate::window) fn new(window: &Window) -> Self {
        let initial = initial_full_screen_state(window);
        if is_panel(window) {
            return Self::detached(initial);
        }
        let (Some(win), Some(view)) = (ns_window(window), content_view(window)) else {
            return Self::detached(initial);
        };
        let weak_view = Weak::from_retained(&view);
        let weak_win = Weak::from_retained(&win);
        let on_redraw: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(view) = weak_view.load() {
                view.set_needs_display(true);
            }
        });
        // SAFETY: `win` is a live `NSWindow` on the main thread; `Drop` removes all observers
        // before `Win` drops the window.
        let mut watch = unsafe { Self::observe_with(win.as_any_object(), Some(weak_win), initial, on_redraw) };
        // SAFETY: `NSWindow.contentLayoutRect` is documented as KVO-compliant; `Drop` removes
        // the observer before `Win` drops the window.
        watch._content_layout_kvo = unsafe {
            ContentLayoutKvo::new(
                &win,
                "contentLayoutRect",
                watch.state.clone(),
                watch.changed.clone(),
                watch.on_redraw.clone(),
            )
        };
        sync_titlebar_observers_for_window(
            &win,
            &watch.titlebar,
            &watch.state,
            &watch.changed,
            &watch.on_redraw,
        );
        watch
    }

    fn detached(initial: super::full_screen::State) -> Self {
        Self {
            observers: Vec::new(),
            window: None,
            titlebar: Rc::new(RefCell::new(TitlebarObservers::default())),
            _content_layout_kvo: None,
            state: Rc::new(Cell::new(initial)),
            changed: Rc::new(Cell::new(false)),
            on_redraw: Rc::new(|| {}),
        }
    }

    /// Registers observers for AppKit's four public full-screen notifications posted for `object`.
    /// Separated from `NSWindow` lookup so off-screen tests can post real `NSNotificationCenter`
    /// notifications against a plain `NSObject` without opening a window.
    #[cfg(test)]
    unsafe fn observe_object(
        object: &AnyObject,
        initial: super::full_screen::State,
        on_redraw: impl Fn() + 'static,
    ) -> Self {
        // SAFETY: caller guarantees `object` is a live ObjC object on the main thread.
        unsafe { Self::observe_with(object, None, initial, Rc::new(on_redraw)) }
    }

    unsafe fn observe_with(
        object: &AnyObject,
        window: Option<Weak<NSWindow>>,
        initial: super::full_screen::State,
        on_redraw: Rc<dyn Fn()>,
    ) -> Self {
        use super::full_screen::{Effect, Event, State, step};

        let state = Rc::new(Cell::new(initial));
        let changed = Rc::new(Cell::new(false));
        let titlebar = Rc::new(RefCell::new(TitlebarObservers::default()));
        let notifications = [
            ("NSWindowWillEnterFullScreenNotification", Event::WillEnter),
            ("NSWindowDidEnterFullScreenNotification", Event::DidEnter),
            ("NSWindowWillExitFullScreenNotification", Event::WillExit),
            ("NSWindowDidExitFullScreenNotification", Event::DidExit),
        ];
        // SAFETY: main thread; each block is retained by the notification center until `Drop`
        // removes its observer token.
        let observers = notifications.into_iter().filter_map(|(name, event)| unsafe {
            let state = state.clone();
            let changed = changed.clone();
            let on_redraw = on_redraw.clone();
            let titlebar = titlebar.clone();
            let window = window.clone();
            add_notification_observer(name, object, move || {
                let mut current = state.get();
                let effects = step(&mut current, event);
                state.set(current);
                if current == State::FullScreen {
                    if let Some(win) = window.as_ref().and_then(Weak::load) {
                        sync_titlebar_observers_for_window(&win, &titlebar, &state, &changed, &on_redraw);
                    }
                } else {
                    clear_titlebar_observers(&titlebar);
                }
                for effect in effects {
                    match effect {
                        Effect::Redraw => {
                            changed.set(true);
                            on_redraw();
                        }
                    }
                }
            })
        }).collect();
        Self { observers, window, titlebar, _content_layout_kvo: None, state, changed, on_redraw }
    }

    /// Attaches detached-titlebar notification observers to arbitrary test objects.
    #[cfg(test)]
    fn observe_titlebar_objects(&self, window: &AnyObject, container: Option<&AnyObject>) {
        attach_titlebar_observers(&self.titlebar, window, container, &self.state, &self.changed, &self.on_redraw);
    }

    /// Current full-screen transition phase.
    pub(in crate::window) fn state(&self) -> super::full_screen::State {
        self.state.get()
    }

    /// Whether the window is entering or in full screen.
    #[cfg(test)]
    pub(in crate::window) fn is_full_screen(&self) -> bool {
        self.state.get().is_full_screen()
    }

    /// Reconciles the state machine against live winit and AppKit full-screen flags, and keeps
    /// detached full-screen titlebar observers attached while in `State::FullScreen`.
    pub(in crate::window) fn sync(&self, winit_full_screen: bool, style_mask_full_screen: bool) {
        let mut current = self.state.get();
        let _ = super::full_screen::step(
            &mut current,
            super::full_screen::Event::Sync { winit_full_screen, style_mask_full_screen },
        );
        self.state.set(current);
        if let Some(win) = self.window.as_ref().and_then(Weak::load) {
            sync_titlebar_observers_for_window(&win, &self.titlebar, &self.state, &self.changed, &self.on_redraw);
        } else if current != super::full_screen::State::FullScreen {
            clear_titlebar_observers(&self.titlebar);
        }
    }

    /// Whether a full-screen transition or menu bar reveal notification requested a redraw since
    /// the last call.
    pub(in crate::window) fn take(&self) -> bool {
        self.changed.replace(false)
    }
}

impl Drop for FullScreenWatch {
    fn drop(&mut self) {
        remove_notification_observers(&self.observers);
        clear_titlebar_observers(&self.titlebar);
    }
}

/// Height in window points that AppKit's revealed full-screen menu bar and titlebar currently
/// cover at the top of `window`'s content. Returns `0.0` outside settled `State::FullScreen`,
/// for adopted panels, or while the menu bar and titlebar are hidden.
pub(in crate::window) fn full_screen_top_inset(window: &Window, state: super::full_screen::State) -> f32 {
    if state != super::full_screen::State::FullScreen || is_panel(window) {
        return 0.0;
    }
    let Some(win) = ns_window(window) else { return 0.0 };
    let style_mask_full_screen = win.style_mask().contains(NSWindowStyleMask::FullScreen);
    if !style_mask_full_screen {
        return 0.0;
    }
    let wf = win.frame();
    let cl = window_content_layout_rect(&win);
    let (has_detached_titlebar_window, detached_titlebar_rect) = match detached_titlebar_parts(&win) {
        None => (false, None),
        Some((tb_win, container)) => {
            let rect = if !tb_win.is_visible() || tb_win.alpha_value() <= 0.0 {
                None
            } else if let Some(container) = container {
                // SAFETY: `container` is a retained, live `NSView` from `tb_win`'s titlebar
                // hierarchy, read on the main thread; `-alphaValue` returns `CGFloat`.
                let view_alpha: CGFloat = unsafe { msg_send![container.as_objc_ptr(), alphaValue] };
                if view_is_hidden_or_has_hidden_ancestor(&container) || view_alpha <= 0.0 {
                    None
                } else {
                    let in_win = container.convert_rect_to_view(container.bounds(), None);
                    let screen = tb_win.convert_rect_to_screen(in_win);
                    Some([screen.origin.x, screen.origin.y, screen.size.width, screen.size.height])
                }
            } else {
                let f = tb_win.frame();
                Some([f.origin.x, f.origin.y, f.size.width, f.size.height])
            };
            (true, rect)
        }
    };
    let menu_bar_height = if NSThread::is_main_thread() {
        // SAFETY: `NSThread::is_main_thread()` verified we are on the AppKit main thread.
        let app = unsafe { NSApplication::shared_application() };
        app.main_menu().map_or(0.0, |menu| {
            // SAFETY: `menu` is a live `NSMenu`; `menuBarHeight` returns `CGFloat`.
            let h: CGFloat = unsafe { msg_send![menu.as_objc_ptr(), menuBarHeight] };
            h
        })
    } else {
        0.0
    };
    super::full_screen::revealed_top_inset(
        state,
        style_mask_full_screen,
        super::full_screen::TopInsetSample {
            window_frame: [wf.origin.x, wf.origin.y, wf.size.width, wf.size.height],
            content_layout_rect: [cl.origin.x, cl.origin.y, cl.size.width, cl.size.height],
            has_detached_titlebar_window,
            detached_titlebar_rect,
            menu_bar_height,
        },
    )
}

/// Whether the traffic lights sit at the window's right: a right-to-left app's titlebar
/// (`traffic_lights::place`).
pub fn traffic_lights_right(window: &Window) -> bool {
    let Some(win) = ns_window(window) else { return false };
    let Some(close) = win.standard_window_button(NSWindowButton::CloseButton) else { return false };
    let in_window = close.window().is_some_and(|w| std::ptr::eq(w.as_ptr(), win.as_ptr()));
    if !in_window { return false; }
    let r = close.convert_rect_to_view(close.bounds(), None);
    r.origin.x > win.frame().size.width * 0.5
}

/// How far in from their edge the traffic lights reach, in window points: the zoom button's
/// trailing edge from the left, or its leading edge from the right where they sit at the right
/// (`traffic_lights_right`); 0 when the buttons don't sit over the content: entering or in full
/// screen, exiting while buttons are still detached from `window`, a standard titlebar, or
/// hidden buttons.
pub(in crate::window) fn titlebar_inset(window: &Window, state: super::full_screen::State) -> f32 {
    let Some(win) = ns_window(window) else { return 0.0 };
    let mask = win.style_mask();
    let Some(zoom) = win.standard_window_button(NSWindowButton::ZoomButton) else { return 0.0 };
    let button_in_window = zoom.window().is_some_and(|w| std::ptr::eq(w.as_ptr(), win.as_ptr()));
    if !super::full_screen::can_read_titlebar_inset(
        state,
        mask.contains(NSWindowStyleMask::FullScreen),
        mask.contains(NSWindowStyleMask::FullSizeContentView),
        !view_is_hidden_or_has_hidden_ancestor(&zoom),
        button_in_window,
    ) {
        return 0.0;
    }
    let r = zoom.convert_rect_to_view(zoom.bounds(), None);
    if traffic_lights_right(window) {
        return (win.frame().size.width - r.origin.x) as f32;
    }
    (r.origin.x + r.size.width) as f32
}

/// How far down, in window points, AppKit moves the window itself from presses on the content
/// view: a full-size-content titlebar the app didn't take over with drag regions. 0 in full
/// screen and for standard titled, borderless and drag-region windows.
pub fn native_titlebar_band(window: &Window) -> f32 {
    if is_panel(window) { return 0.0; }
    let Some(win) = ns_window(window) else { return 0.0 };
    let mask = win.style_mask();
    if !mask.contains(NSWindowStyleMask::Titled | NSWindowStyleMask::FullSizeContentView) || mask.contains(NSWindowStyleMask::FullScreen) {
        return 0.0;
    }
    if !window.mouse_down_can_move_window() { return 0.0; }
    let content = window_content_layout_rect(&win);
    (win.frame().size.height - content.size.height).max(0.0) as f32
}

pub fn double_click_interval() -> f64 {
    // SAFETY: `+[NSEvent doubleClickInterval]` returns `NSTimeInterval` (`f64`).
    unsafe { msg_send![class!(NSEvent), doubleClickInterval] }
}

/// Resolved macOS titlebar double-click action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DoubleClickAction {
    Minimize,
    Zoom,
    None,
}

/// Maps macOS's `AppleActionOnDoubleClick` default for `window`. Adopted `NSPanel`s always
/// return `None` so neither `miniaturize:` nor `zoom:` (nor winit's borderless `setStyleMask:` /
/// `setFrame:display:` fallback) can reach winit's hidden source `NSWindow`.
pub(crate) fn double_click_action(setting: Option<&str>, panel: bool) -> DoubleClickAction {
    if panel { return DoubleClickAction::None; }
    match setting {
        Some("Minimize") => DoubleClickAction::Minimize,
        Some("None") => DoubleClickAction::None,
        _ => DoubleClickAction::Zoom,
    }
}

/// Whether the window is zoomed (maximized). Borderless and non-resizable windows cannot zoom
/// natively on macOS and return `false` without mutating `styleMask` (unlike winit's
/// `Window::is_maximized`).
pub fn is_maximized(window: &Window) -> bool {
    let Some(win) = ns_window(window) else { return false };
    let mask = win.style_mask();
    if !mask.contains(NSWindowStyleMask::Titled | NSWindowStyleMask::Resizable) {
        return false;
    }
    win.is_zoomed()
}

/// Whether a deferred `-[NSWindow zoom:]` / `performZoom:` callback may still run on the next
/// main-runloop turn (guards windows that hid, minimized, or entered full screen in between).
pub(crate) const fn should_run_deferred_zoom(visible: bool, miniaturized: bool, full_screen: bool) -> bool {
    visible && !miniaturized && !full_screen
}

/// Defers `-[NSWindow zoom:]` / `performZoom:` to the next main-runloop turn via `run_later` so
/// winit's active event handler returns before AppKit's `setFrame:display:animate:YES` loop runs
/// and every intermediate `WindowEvent::Resized` dispatches immediately into `Host::on_resized`.
fn defer_ns_window_zoom(win: &Retained<NSWindow>, perform: bool) {
    let weak = Weak::from_retained(win);
    crate::platform::macos::run_later("window zoom", move || {
        let Some(win) = weak.load() else { return };
        let full_screen = win.style_mask().contains(NSWindowStyleMask::FullScreen);
        if !should_run_deferred_zoom(win.is_visible(), win.is_miniaturized(), full_screen) { return; }
        if perform {
            // SAFETY: `win` is a live `NSWindow` on the main run loop; `performZoom:` accepts `nil`.
            unsafe { let (): () = msg_send![win.as_objc_ptr(), performZoom: std::ptr::null::<AnyObject>()]; }
        } else {
            win.zoom(None);
        }
    });
}

fn defer_zoom_if_resizable(window: &Window) -> bool {
    let Some(win) = ns_window(window) else { return false };
    let mask = win.style_mask();
    if !mask.contains(NSWindowStyleMask::Resizable) { return false; }
    if !mask.contains(NSWindowStyleMask::FullScreen) && window.fullscreen().is_none() {
        defer_ns_window_zoom(&win, false);
    }
    true
}

/// System Settings › Desktop & Dock › "Double-click a window's title bar to".
pub fn titlebar_double_click(window: &Window) {
    let action = NSUserDefaults::standard_user_defaults()
        .string_for_key(&NSString::from_str("AppleActionOnDoubleClick"));
    match double_click_action(action.map(|s| s.to_string_utf8()).as_deref(), is_panel(window)) {
        DoubleClickAction::Minimize => window.set_minimized(true),
        DoubleClickAction::Zoom if !defer_zoom_if_resizable(window) => window.set_maximized(!window.is_maximized()),
        DoubleClickAction::Zoom | DoubleClickAction::None => {}
    }
}

/// Toggles maximized / zoomed state on macOS, deferring `-[NSWindow zoom:]` out of winit's active
/// event handler for resizable windows so intermediate animation frames render synchronously.
pub fn toggle_maximized(window: &Window) {
    if is_panel(window) { return; }
    let maximized = is_maximized(window);
    if !(maximized || window.enabled_buttons().contains(winit::window::WindowButtons::MAXIMIZE)) { return; }
    if !defer_zoom_if_resizable(window) { window.set_maximized(!maximized); }
}

/// Triggers standard macOS window zoom (`-[NSWindow performZoom:]`), falling back to
/// `-[NSWindow zoom:]` when standard traffic lights are hidden so custom chrome zooms without
/// AppKit beeping. Defers the AppKit zoom call to the next main-runloop turn so intermediate
/// animation steps dispatch immediately outside winit's active event handler. Returns `false` for
/// adopted panels, borderless or non-resizable windows, full-screen windows, windows with a
/// disabled zoom button, or off the main thread.
pub fn zoom(window: &Window) -> bool {
    if !NSThread::is_main_thread() { return false; }
    if is_panel(window) {
        return false;
    }
    let Some(win) = ns_window(window) else { return false };
    let mask = win.style_mask();
    let zoom_button = win.standard_window_button(NSWindowButton::ZoomButton);
    let zoom_button_visible = zoom_button
        .as_deref()
        .is_some_and(|b| !view_is_hidden_or_has_hidden_ancestor(b));
    let zoom_button_enabled = zoom_button.as_deref().is_none_or(|b| {
        // SAFETY: `b` is a live `NSButton` on the main thread; `isEnabled` returns `BOOL`.
        let enabled: BOOL = unsafe { msg_send![b.as_objc_ptr(), isEnabled] };
        from_objc_bool(enabled)
    });
    match crate::window::handle::macos_zoom_action(
        false,
        mask.contains(NSWindowStyleMask::Titled),
        mask.contains(NSWindowStyleMask::Resizable),
        mask.contains(NSWindowStyleMask::FullScreen) || window.fullscreen().is_some(),
        zoom_button_visible,
        zoom_button_enabled,
    ) {
        crate::window::handle::MacZoomAction::PerformZoom => {
            defer_ns_window_zoom(&win, true);
            true
        }
        crate::window::handle::MacZoomAction::Zoom => {
            defer_ns_window_zoom(&win, false);
            true
        }
        crate::window::handle::MacZoomAction::Ignore => false,
    }
}
