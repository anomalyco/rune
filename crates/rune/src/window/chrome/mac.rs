//! macOS titlebar behaviour: drag regions, the full-screen watch, the titlebar inset and the
//! double-click action.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, CString, c_void};
use std::rc::Rc;
use std::sync::OnceLock;

use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{ClassType, MainThreadMarker, Message, msg_send, sel};
use objc2_app_kit::{NSApplication, NSEvent, NSView, NSWindow, NSWindowButton, NSWindowStyleMask};
use objc2_core_foundation::CGFloat;
use objc2_foundation::{NSObject, NSString, NSUserDefaults};
use winit::window::Window;
use crate::platform::macos::{content_view, has_subclass, is_panel, is_panel_object, kvo_observed, ns_window};

#[cfg(test)]
#[path = "mac_tests.rs"]
mod tests;

unsafe extern "C" fn cannot_move_window(_: &AnyObject, _: Sel) -> Bool {
    Bool::NO
}

/// The content view stops AppKit from moving the window when the titlebar band is pressed;
/// only `.window_drag()` regions move it. Install an equal-sized subclass on this instance,
/// never a method on winit's shared class. Other windows keep their original class.
pub fn own_window_dragging(window: &Window) {
    let Some(view) = content_view(window) else { return };
    let Some(win) = view.window() else { return };
    let panel = is_panel_object(&win);
    let full_size = win.styleMask().contains(NSWindowStyleMask::FullSizeContentView);
    let borderless = !win.styleMask().contains(NSWindowStyleMask::Titled);
    let chrome = crate::Chrome { full_size_content: full_size, drag_regions: true, ..crate::Chrome::DEFAULT };
    if !super::uses_drag_regions(chrome, borderless, panel) { return; }
    // SAFETY: `view` is a live winit content view on the main thread, as `scope_drag_regions` requires.
    unsafe { scope_drag_regions(&view) };
}

/// Main-thread native views only. The subclass adds no ivars, preserving winit's layout,
/// methods and deallocation. Registered classes live for the process lifetime.
/// Skips views already observed with KVO so Rune never places a subclass above KVO's.
unsafe fn scope_drag_regions(view: &AnyObject) {
    if has_subclass(view, b"RuneDragRegions_") { return; }
    // SAFETY: caller guarantees `view` is a live ObjC object on the main thread.
    if unsafe { kvo_observed(view) } { return; }
    let base = view.class();
    let Ok(name) = CString::new(format!("RuneDragRegions_{}", base.name().to_string_lossy())) else { return };
    let class = match ClassBuilder::new(&name, base) {
        Some(mut builder) => {
            // SAFETY: the signature matches -[NSView mouseDownCanMoveWindow].
            unsafe { builder.add_method(sel!(mouseDownCanMoveWindow), cannot_move_window as unsafe extern "C" fn(_, _) -> _) };
            builder.register()
        }
        None => AnyClass::get(&name).expect("register Rune drag-region view"),
    };
    // SAFETY: called on a live view on the main thread. Only its isa changes, to a subclass
    // without ivars; the original class is never modified.
    unsafe { AnyObject::set_class(view, class) };
}

/// Whether AppKit's `NSWindowStyleMask::FullScreen` bit is set on `window`.
pub fn style_mask_full_screen(window: &Window) -> bool {
    ns_window(window).is_some_and(|w| w.styleMask().contains(NSWindowStyleMask::FullScreen))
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
    tokens: Vec<Retained<NSObject>>,
}

fn remove_notification_observers(tokens: &[Retained<NSObject>]) {
    if tokens.is_empty() { return; }
    let Some(center_class) = AnyClass::get(c"NSNotificationCenter") else { return };
    for token in tokens {
        // SAFETY: removes an observer token previously added to the default notification center.
        unsafe {
            let center: Retained<AnyObject> = msg_send![center_class, defaultCenter];
            let _: () = msg_send![&*center, removeObserver: &**token];
        }
    }
}

unsafe fn add_notification_observer(
    name: &str,
    object: &AnyObject,
    handler: impl Fn() + 'static,
) -> Option<Retained<NSObject>> {
    let center_class = AnyClass::get(c"NSNotificationCenter")?;
    let block = block2::RcBlock::new(move |_: *mut AnyObject| {
        drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(&handler)));
    });
    // SAFETY: main thread; `block` is retained by the notification center until the returned
    // observer token is passed to `removeObserver:`.
    unsafe {
        let center: Retained<AnyObject> = msg_send![center_class, defaultCenter];
        let name = NSString::from_str(name);
        msg_send![
            &*center,
            addObserverForName: &*name,
            object: object,
            queue: std::ptr::null::<AnyObject>(),
            usingBlock: &*block
        ]
    }
}

struct KvoCallback {
    thread: std::thread::ThreadId,
    state: Rc<Cell<super::full_screen::State>>,
    changed: Rc<Cell<bool>>,
    on_redraw: Rc<dyn Fn()>,
}

extern "C" fn content_layout_kvo_changed(
    _: &AnyObject,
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
    static CLASS: OnceLock<usize> = OnceLock::new();
    let raw = *CLASS.get_or_init(|| {
        const NAME: &CStr = c"RuneContentLayoutKvoObserver";
        let class = AnyClass::get(NAME).or_else(|| {
            let mut builder = ClassBuilder::new(NAME, NSObject::class())?;
            // SAFETY: `content_layout_kvo_changed` matches `observeValueForKeyPath:ofObject:change:context:`.
            unsafe {
                builder.add_method(
                    sel!(observeValueForKeyPath:ofObject:change:context:),
                    content_layout_kvo_changed as extern "C" fn(_, _, _, _, _, _),
                );
            }
            Some(builder.register())
        });
        class.map_or(0, |c| c as *const AnyClass as usize)
    });
    if raw == 0 { return None; }
    // SAFETY: `raw` is a static registered `AnyClass` pointer stored above.
    let class = unsafe { &*(raw as *const AnyClass) };
    // SAFETY: `new` on our `NSObject` subclass returns a retained instance.
    let observer: Retained<AnyObject> = unsafe { msg_send![class, new] };
    Some(observer)
}

struct ContentLayoutKvo<T: Message = NSWindow> {
    target: Weak<T>,
    key_path: Retained<NSString>,
    observer: Retained<AnyObject>,
    context: *mut KvoCallback,
}

impl<T: Message> ContentLayoutKvo<T> {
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
            let _: () = msg_send![
                &**target,
                addObserver: &*observer,
                forKeyPath: &*key_path,
                options: 0usize,
                context: context.cast::<c_void>()
            ];
        }
        Some(Self { target: Weak::from_retained(target), key_path, observer, context })
    }
}

impl<T: Message> Drop for ContentLayoutKvo<T> {
    fn drop(&mut self) {
        if let Some(target) = self.target.load() {
            // SAFETY: removes the exact observer and context registered in `new`.
            unsafe {
                let _: () = msg_send![
                    &*target,
                    removeObserver: &*self.observer,
                    forKeyPath: &*self.key_path,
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
    let close = win.standardWindowButton(NSWindowButton::CloseButton)?;
    let tb_win = close.window()?;
    if std::ptr::eq(Retained::as_ptr(&tb_win), win as *const NSWindow) {
        return None;
    }
    // SAFETY: AppKit's standard window button hierarchy on the main thread.
    let container = unsafe { close.superview() }.and_then(|parent| {
        // SAFETY: `parent` is a live `NSView` in `tb_win`'s hierarchy on the main thread.
        unsafe { parent.superview() }
            .filter(|grandparent| {
                grandparent.window().is_some_and(|w| std::ptr::eq(Retained::as_ptr(&w), Retained::as_ptr(&tb_win)))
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
        &tb_win,
        container.as_deref().map(|v: &NSView| -> &AnyObject { v }),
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
    observers: Vec<Retained<NSObject>>,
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
                view.setNeedsDisplay(true);
            }
        });
        // SAFETY: `win` is a live `NSWindow` on the main thread; `Drop` removes all observers
        // before `Win` drops the window.
        let mut watch = unsafe { Self::observe_with(&win, Some(weak_win), initial, on_redraw) };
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
    let style_mask_full_screen = win.styleMask().contains(NSWindowStyleMask::FullScreen);
    if !style_mask_full_screen {
        return 0.0;
    }
    let wf = win.frame();
    let cl = win.contentLayoutRect();
    let (has_detached_titlebar_window, detached_titlebar_rect) = match detached_titlebar_parts(&win) {
        None => (false, None),
        Some((tb_win, container)) => {
            // SAFETY: `alphaValue` returns `CGFloat` on live AppKit `NSWindow`/`NSView` objects.
            let tb_alpha: CGFloat = unsafe { msg_send![&*tb_win, alphaValue] };
            let rect = if !tb_win.isVisible() || tb_alpha <= 0.0 {
                None
            } else if let Some(container) = container {
                // SAFETY: `container` is a retained, live `NSView` from `tb_win`'s titlebar
                // hierarchy, read on the main thread; `-alphaValue` takes no arguments and
                // returns `CGFloat`, the type it is read as.
                let view_alpha: CGFloat = unsafe { msg_send![&*container, alphaValue] };
                if container.isHiddenOrHasHiddenAncestor() || view_alpha <= 0.0 {
                    None
                } else {
                    let in_win = container.convertRect_toView(container.bounds(), None);
                    let screen = tb_win.convertRectToScreen(in_win);
                    Some([screen.origin.x, screen.origin.y, screen.size.width, screen.size.height])
                }
            } else {
                let f = tb_win.frame();
                Some([f.origin.x, f.origin.y, f.size.width, f.size.height])
            };
            (true, rect)
        }
    };
    let menu_bar_height = MainThreadMarker::new().map_or(0.0, |mtm| {
        let app = NSApplication::sharedApplication(mtm);
        // SAFETY: `mainMenu` returns an `NSMenu` or `nil`; `menuBarHeight` returns `CGFloat`.
        unsafe {
            let menu: *mut AnyObject = msg_send![&*app, mainMenu];
            if menu.is_null() {
                0.0
            } else {
                let h: CGFloat = msg_send![menu, menuBarHeight];
                h
            }
        }
    });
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
    let Some(close) = win.standardWindowButton(NSWindowButton::CloseButton) else { return false };
    let in_window = close.window().is_some_and(|w| {
        std::ptr::eq(objc2::rc::Retained::as_ptr(&w), objc2::rc::Retained::as_ptr(&win))
    });
    if !in_window { return false; }
    let r = close.convertRect_toView(close.bounds(), None);
    r.origin.x > win.frame().size.width * 0.5
}

/// How far in from their edge the traffic lights reach, in window points: the zoom button's
/// trailing edge from the left, or its leading edge from the right where they sit at the right
/// (`traffic_lights_right`); 0 when the buttons don't sit over the content: entering or in full
/// screen, exiting while buttons are still detached from `window`, a standard titlebar, or
/// hidden buttons.
pub(in crate::window) fn titlebar_inset(window: &Window, state: super::full_screen::State) -> f32 {
    let Some(win) = ns_window(window) else { return 0.0 };
    let mask = win.styleMask();
    let Some(zoom) = win.standardWindowButton(NSWindowButton::ZoomButton) else { return 0.0 };
    let button_in_window = zoom.window().is_some_and(|w| {
        std::ptr::eq(objc2::rc::Retained::as_ptr(&w), objc2::rc::Retained::as_ptr(&win))
    });
    if !super::full_screen::can_read_titlebar_inset(
        state,
        mask.contains(NSWindowStyleMask::FullScreen),
        mask.contains(NSWindowStyleMask::FullSizeContentView),
        !zoom.isHiddenOrHasHiddenAncestor(),
        button_in_window,
    ) {
        return 0.0;
    }
    let r = zoom.convertRect_toView(zoom.bounds(), None);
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
    let mask = win.styleMask();
    if !mask.contains(NSWindowStyleMask::Titled | NSWindowStyleMask::FullSizeContentView) || mask.contains(NSWindowStyleMask::FullScreen) {
        return 0.0;
    }
    if content_view(window).is_some_and(|v| has_subclass(&v, b"RuneDragRegions_")) { return 0.0; }
    let content = win.contentLayoutRect();
    (win.frame().size.height - content.size.height).max(0.0) as f32
}

pub fn double_click_interval() -> f64 {
    NSEvent::doubleClickInterval()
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
    let mask = win.styleMask();
    if !mask.contains(NSWindowStyleMask::Titled | NSWindowStyleMask::Resizable) {
        return false;
    }
    win.isZoomed()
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
        let full_screen = win.styleMask().contains(NSWindowStyleMask::FullScreen);
        if !should_run_deferred_zoom(win.isVisible(), win.isMiniaturized(), full_screen) { return; }
        if perform { win.performZoom(None); } else { win.zoom(None); }
    });
}

fn defer_zoom_if_resizable(window: &Window) -> bool {
    let Some(win) = ns_window(window) else { return false };
    let mask = win.styleMask();
    if !mask.contains(NSWindowStyleMask::Resizable) { return false; }
    if !mask.contains(NSWindowStyleMask::FullScreen) && window.fullscreen().is_none() {
        defer_ns_window_zoom(&win, false);
    }
    true
}

/// System Settings › Desktop & Dock › "Double-click a window's title bar to".
pub fn titlebar_double_click(window: &Window) {
    let action = NSUserDefaults::standardUserDefaults().stringForKey(&NSString::from_str("AppleActionOnDoubleClick"));
    match double_click_action(action.map(|s| s.to_string()).as_deref(), is_panel(window)) {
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
    let Some(_mtm) = MainThreadMarker::new() else { return false };
    if is_panel(window) {
        return false;
    }
    let Some(win) = ns_window(window) else { return false };
    let mask = win.styleMask();
    let zoom_button = win.standardWindowButton(NSWindowButton::ZoomButton);
    let zoom_button_visible = zoom_button
        .as_ref()
        .is_some_and(|b| !b.isHiddenOrHasHiddenAncestor());
    let zoom_button_enabled = zoom_button
        .as_ref()
        .is_none_or(|b| b.isEnabled());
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
