//! Optional X11 XIM manager (persistent preedit XIC across `set_ime_allowed`, IM reconnect
//! preserving `allowed_windows`/`focused_windows`, zero `x11-dl`, zero callback aliasing).

#![allow(unsafe_code)]

pub(crate) mod context;
pub(crate) mod ffi;

use std::collections::{HashMap, HashSet};
use std::ffi::{CString, c_int, c_short, c_void};
use std::os::fd::RawFd;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};

use rune_core::linux_x11::xproto::KeyPressEvent;

use self::context::ImeContext;
use self::ffi::{
    Display, XEvent, XIM, XIMCallback, XIMPreeditCallbacks, XIMPreeditNothing, XIMStatusNothing,
    XIMStyle, XIMStyles, XKeyEvent, XPointer, XlibFfi,
};

/// IME lifecycle / composition event emitted from XIM callbacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ImeEvent {
    Enabled,
    Start,
    Update(String, usize),
    End,
    Disabled,
}

/// Request queued from [`X11Window`](super::window::X11Window) to the XIM manager.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ImeRequest {
    Allow(u32, bool),
    Position(u32, i16, i16),
}

/// Replayed or committed event drained from the dedicated XIM `Display*` queue.
#[derive(Debug)]
pub(crate) enum XimDrainedEvent {
    Commit(u32, String),
    ReplayedKey { window: u32, keycode: u32, pressed: bool },
}

/// Independently heap-owned atomic flags touched by Xlib IM destroy/instantiate callbacks.
///
/// Never mutably borrowed across FFI calls, eliminating any risk of reentrant `&mut` aliasing.
struct XimCallbackState {
    im_destroyed: AtomicBool,
    im_instantiate_requested: AtomicBool,
}

struct XimInner {
    xlib: XlibFfi,
    display: *mut Display,
    im: Option<XIM>,
    preedit_style: XIMStyle,
    contexts: HashMap<u32, Option<ImeContext>>,
    focused_windows: HashSet<u32>,
    allowed_windows: HashSet<u32>,
    event_sender: Sender<(u32, ImeEvent)>,
    is_destroyed: bool,
    destroy_cb: XIMCallback,
    /// Dropped AFTER `XUnregisterIMInstantiateCallback`, `XDestroyIC`, `XCloseIM`, and
    /// `XCloseDisplay` so callback client_data pointers stay valid for every Xlib call.
    cb_state: Box<XimCallbackState>,
}

unsafe extern "C" fn silent_x_error_handler(_dpy: *mut Display, _ev: *mut c_void) -> c_int {
    0
}

unsafe extern "C" fn im_destroy_cb(_im: XIM, client_data: XPointer, _call_data: XPointer) {
    catch_unwind(AssertUnwindSafe(|| {
        if client_data.is_null() {
            return;
        }
        // SAFETY: `client_data` points to `XimCallbackState` owned by `XimManager` and only
        // accessed via atomic operations (no `&mut` aliasing).
        let state = unsafe { &*client_data.cast::<XimCallbackState>() };
        state.im_destroyed.store(true, Ordering::Release);
    })).ok();
}

unsafe extern "C" fn im_instantiate_cb(
    display: *mut Display,
    client_data: XPointer,
    _call_data: XPointer,
) {
    catch_unwind(AssertUnwindSafe(|| {
        if client_data.is_null() || display.is_null() {
            return;
        }
        // SAFETY: `client_data` points to `XimCallbackState` owned by `XimManager` and only
        // accessed via atomic operations (no `&mut` aliasing).
        let state = unsafe { &*client_data.cast::<XimCallbackState>() };
        state.im_instantiate_requested.store(true, Ordering::Release);
    })).ok();
}

impl XimInner {
    fn cb_state_ptr(&self) -> XPointer {
        (&*self.cb_state as *const XimCallbackState as *mut XimCallbackState).cast()
    }

    fn open_im(&self) -> Option<(XIM, XIMStyle)> {
        let mut candidates = Vec::new();
        if let Some(xmod) = rune_core::env::var("XMODIFIERS") {
            if !xmod.is_empty() {
                candidates.push(xmod);
            }
        }
        candidates.push(String::new());
        candidates.push(String::from("@im=none"));

        for modifier in candidates {
            let Ok(cmod) = CString::new(modifier) else {
                continue;
            };
            // SAFETY: `cmod` is a valid C string and `self.display` is a live `Display*`.
            unsafe { (self.xlib.XSetLocaleModifiers)(cmod.as_ptr()) };
            // SAFETY: `self.display` is live.
            let im = unsafe {
                (self.xlib.XOpenIM)(self.display, ptr::null_mut(), ptr::null_mut(), ptr::null_mut())
            };
            if !im.is_null() {
                let style = self.pick_style(im);
                return Some((im, style));
            }
        }
        None
    }

    fn pick_style(&self, im: XIM) -> XIMStyle {
        let mut styles_ptr: *mut XIMStyles = ptr::null_mut();
        // SAFETY: Querying supported input styles from live `im`.
        let err = unsafe {
            (self.xlib.XGetIMValues)(
                im,
                c"queryInputStyle".as_ptr(),
                &mut styles_ptr as *mut *mut XIMStyles,
                ptr::null::<c_void>(),
            )
        };
        let mut chosen = XIMPreeditNothing | XIMStatusNothing;
        if err.is_null() && !styles_ptr.is_null() {
            // SAFETY: `styles_ptr` was returned by `XGetIMValues` with `count_styles` entries.
            let styles = unsafe { &*styles_ptr };
            if !styles.supported_styles.is_null() && styles.count_styles > 0 {
                // SAFETY: `supported_styles` points to `count_styles` `XIMStyle` values.
                let slice = unsafe {
                    std::slice::from_raw_parts(
                        styles.supported_styles,
                        usize::from(styles.count_styles),
                    )
                };
                if let Some(&s) = slice
                    .iter()
                    .find(|&&s| (s & XIMPreeditCallbacks) != 0 && (s & XIMStatusNothing) != 0)
                {
                    chosen = s;
                }
            }
            // SAFETY: `styles_ptr` was allocated by Xlib and freed via `XFree`.
            unsafe { (self.xlib.XFree)(styles_ptr.cast()) };
        }
        chosen
    }

    fn install_destroy_cb(&mut self, im: XIM) {
        self.destroy_cb =
            XIMCallback { client_data: self.cb_state_ptr(), callback: Some(im_destroy_cb) };
        // SAFETY: `im` is live and `self.destroy_cb` lives inside `XimInner`.
        unsafe {
            (self.xlib.XSetIMValues)(
                im,
                c"destroyCallback".as_ptr(),
                &mut self.destroy_cb as *mut XIMCallback,
                ptr::null::<c_void>(),
            );
        }
    }

    /// Reconciles deferred IM destroy/instantiate notifications strictly outside Xlib callbacks.
    fn sync_im_lifecycle(&mut self) {
        if self.cb_state.im_destroyed.swap(false, Ordering::AcqRel) {
            self.im = None;
            self.is_destroyed = true;
            for ctx in self.contexts.values_mut() {
                // Server already tore down IM; drop Rust wrappers without calling `XDestroyIC`.
                *ctx = None;
            }
        }
        if self.cb_state.im_instantiate_requested.swap(false, Ordering::AcqRel)
            && (self.im.is_none() || self.is_destroyed)
        {
            self.reconnect_im();
        }
    }

    fn reconnect_im(&mut self) {
        let Some((im, style)) = self.open_im() else {
            return;
        };
        // Destroy any retained XICs before installing the new XIM so `destroy_context` still
        // observes the previous IM's lifecycle state (skipping `XDestroyIC` if it died).
        let previous = std::mem::take(&mut self.contexts);
        let mut windows = Vec::with_capacity(previous.len());
        for (window, ctx) in previous {
            let old_spot = ctx.as_ref().map(|ic| ic.spot);
            if let Some(old) = ctx {
                self.destroy_context(old);
            }
            windows.push((window, old_spot));
        }
        self.install_destroy_cb(im);
        self.im = Some(im);
        self.preedit_style = style;
        self.is_destroyed = false;

        let mut rebuilt = HashMap::with_capacity(windows.len());
        for (window, old_spot) in windows {
            // Read permission from `allowed_windows` independently of XIC existence so IM
            // reconnects after `set_ime_allowed(false)` never re-enable IME on a password field.
            let is_allowed = self.allowed_windows.contains(&window);
            let mut ctx = ImeContext::new(
                &self.xlib,
                im,
                window,
                is_allowed,
                self.preedit_style,
                self.event_sender.clone(),
            );
            if let Some(ref mut ic) = ctx {
                if let Some(spot) = old_spot {
                    if spot.x != 0 || spot.y != 0 {
                        ic.set_spot(&self.xlib, spot.x, spot.y);
                    }
                }
                if is_allowed && self.focused_windows.contains(&window) {
                    ic.focus(&self.xlib);
                }
            }
            rebuilt.insert(window, ctx);
        }
        self.contexts = rebuilt;
        // SAFETY: `self.display` is live.
        unsafe { (self.xlib.XFlush)(self.display) };
    }

    /// Destroys `ctx`'s XIC BEFORE dropping `ctx` (and its boxed `PreeditClientData`), so Xlib
    /// preedit callbacks invoked during `XDestroyIC` always see valid client data.
    fn destroy_context(&self, ctx: ImeContext) {
        if !self.is_destroyed
            && self.im.is_some()
            && !self.cb_state.im_destroyed.load(Ordering::Acquire)
            && !ctx.ic.is_null()
        {
            // SAFETY: `ctx.ic` is a live `XIC` owned by `self.im`, and `ctx._client_data` stays
            // alive until `XDestroyIC` returns.
            unsafe { (self.xlib.XDestroyIC)(ctx.ic) };
        }
        drop(ctx);
    }
}

/// Optional XIM manager owning a dedicated `libX11.so.6` `Display*` for IME composition.
pub(crate) struct XimManager {
    inner: XimInner,
    event_rx: Receiver<(u32, ImeEvent)>,
}

impl XimManager {
    /// Initializes XIM if `libX11.so.6` is present and an X display is reachable.
    pub(crate) fn new() -> Option<Self> {
        // SAFETY: `setlocale(LC_CTYPE, "")` is standard POSIX locale initialization.
        unsafe { libc::setlocale(libc::LC_CTYPE, c"".as_ptr()) };

        let xlib = XlibFfi::load()?;
        // SAFETY: `XInitThreads` / `XSetErrorHandler` / `XOpenDisplay` are standard Xlib calls.
        let display = unsafe {
            (xlib.XInitThreads)();
            (xlib.XSetErrorHandler)(Some(silent_x_error_handler));
            (xlib.XOpenDisplay)(ptr::null())
        };
        if display.is_null() {
            return None;
        }
        let (event_tx, event_rx) = mpsc::channel();
        let cb_state = Box::new(XimCallbackState {
            im_destroyed: AtomicBool::new(false),
            im_instantiate_requested: AtomicBool::new(false),
        });
        let mut inner = XimInner {
            xlib,
            display,
            im: None,
            preedit_style: XIMPreeditNothing | XIMStatusNothing,
            contexts: HashMap::new(),
            focused_windows: HashSet::new(),
            allowed_windows: HashSet::new(),
            event_sender: event_tx,
            is_destroyed: true,
            destroy_cb: XIMCallback { client_data: ptr::null_mut(), callback: None },
            cb_state,
        };
        inner.reconnect_im();
        let cb_ptr = inner.cb_state_ptr();
        // SAFETY: `cb_state` is heap-pinned for the lifetime of `XimManager` and unregistered
        // before being dropped.
        unsafe {
            (inner.xlib.XRegisterIMInstantiateCallback)(
                inner.display,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                Some(im_instantiate_cb),
                cb_ptr,
            );
            (inner.xlib.XFlush)(inner.display);
        }
        Some(Self { inner, event_rx })
    }

    pub(crate) fn fd(&self) -> RawFd {
        // SAFETY: `self.inner.display` is a live `Display*`.
        unsafe { (self.inner.xlib.XConnectionNumber)(self.inner.display) }
    }

    pub(crate) fn try_recv_event(&self) -> Option<(u32, ImeEvent)> {
        self.event_rx.try_recv().ok()
    }

    pub(crate) fn create_context(&mut self, window: u32, with_ime: bool) {
        self.inner.sync_im_lifecycle();
        if with_ime {
            self.inner.allowed_windows.insert(window);
        } else {
            self.inner.allowed_windows.remove(&window);
        }
        let ctx = if self.inner.is_destroyed {
            None
        } else if let Some(im) = self.inner.im {
            ImeContext::new(
                &self.inner.xlib,
                im,
                window,
                with_ime,
                self.inner.preedit_style,
                self.inner.event_sender.clone(),
            )
        } else {
            None
        };
        if let Some(Some(old)) = self.inner.contexts.insert(window, ctx) {
            self.inner.destroy_context(old);
        }
        if with_ime {
            self.inner.event_sender.send((window, ImeEvent::Enabled)).ok();
        }
        // SAFETY: `self.inner.display` is live.
        unsafe { (self.inner.xlib.XFlush)(self.inner.display) };
        self.inner.sync_im_lifecycle();
    }

    pub(crate) fn remove_context(&mut self, window: u32) {
        self.inner.sync_im_lifecycle();
        self.inner.focused_windows.remove(&window);
        self.inner.allowed_windows.remove(&window);
        if let Some(Some(ctx)) = self.inner.contexts.remove(&window) {
            self.inner.destroy_context(ctx);
        }
        self.inner.sync_im_lifecycle();
    }

    pub(crate) fn is_ime_allowed(&self, window: u32) -> bool {
        if self.inner.is_destroyed
            || self.inner.cb_state.im_destroyed.load(Ordering::Acquire)
            || !self.inner.allowed_windows.contains(&window)
        {
            return false;
        }
        matches!(self.inner.contexts.get(&window), Some(Some(ctx)) if ctx.is_allowed())
    }

    pub(crate) fn focus(&mut self, window: u32) {
        self.inner.sync_im_lifecycle();
        self.inner.focused_windows.insert(window);
        if self.inner.is_destroyed || !self.inner.allowed_windows.contains(&window) {
            return;
        }
        if let Some(Some(ctx)) = self.inner.contexts.get(&window) {
            if ctx.is_allowed() {
                ctx.focus(&self.inner.xlib);
                // SAFETY: `self.inner.display` is live.
                unsafe { (self.inner.xlib.XFlush)(self.inner.display) };
            }
        }
        self.inner.sync_im_lifecycle();
    }

    pub(crate) fn unfocus(&mut self, window: u32) {
        self.inner.sync_im_lifecycle();
        self.inner.focused_windows.remove(&window);
        if self.inner.is_destroyed {
            return;
        }
        if let Some(Some(ctx)) = self.inner.contexts.get(&window) {
            ctx.unfocus(&self.inner.xlib);
            // SAFETY: `self.inner.display` is live.
            unsafe { (self.inner.xlib.XFlush)(self.inner.display) };
        }
        self.inner.sync_im_lifecycle();
    }

    pub(crate) fn set_spot(&mut self, window: u32, x: c_short, y: c_short) {
        self.inner.sync_im_lifecycle();
        if self.inner.is_destroyed {
            return;
        }
        if let Some(Some(ctx)) = self.inner.contexts.get_mut(&window) {
            ctx.set_spot(&self.inner.xlib, x, y);
            // SAFETY: `self.inner.display` is live.
            unsafe { (self.inner.xlib.XFlush)(self.inner.display) };
        }
        self.inner.sync_im_lifecycle();
    }

    /// Toggles IME permission for `window`, preserving any preedit-capable `XIC` across
    /// `set_ime_allowed(false/true)` (`Xutf8ResetIC` + `XUnsetICFocus`/`XSetICFocus`) so `fcitx5`
    /// keeps the user's active input method layout.
    pub(crate) fn set_ime_allowed(&mut self, window: u32, allowed: bool) {
        self.inner.sync_im_lifecycle();
        let was_allowed = self.inner.allowed_windows.contains(&window);
        if allowed {
            self.inner.allowed_windows.insert(window);
        } else {
            self.inner.allowed_windows.remove(&window);
        }

        if self.inner.is_destroyed {
            if let Some(Some(ctx)) = self.inner.contexts.get_mut(&window) {
                ctx.set_allowed(allowed);
            }
            if was_allowed && !allowed {
                self.inner.event_sender.send((window, ImeEvent::Disabled)).ok();
            }
            return;
        }

        let was_focused = self.inner.focused_windows.contains(&window);
        if let Some(Some(ctx)) = self.inner.contexts.get_mut(&window) {
            if allowed == ctx.is_allowed() {
                return;
            }
            if ctx.has_preedit_style() {
                if allowed {
                    ctx.set_allowed(true);
                    if was_focused {
                        ctx.focus(&self.inner.xlib);
                    }
                } else {
                    ctx.set_allowed(false);
                    ctx.reset(&self.inner.xlib);
                    ctx.unfocus(&self.inner.xlib);
                }
                // SAFETY: `self.inner.display` is live.
                unsafe { (self.inner.xlib.XFlush)(self.inner.display) };
                let ev = if allowed { ImeEvent::Enabled } else { ImeEvent::Disabled };
                self.inner.event_sender.send((window, ev)).ok();
                self.inner.sync_im_lifecycle();
                return;
            }
        }

        let prev_spot = self
            .inner
            .contexts
            .get(&window)
            .and_then(|c| c.as_ref())
            .map(|c| c.spot)
            .filter(|s| s.x != 0 || s.y != 0);
        if let Some(Some(old)) = self.inner.contexts.remove(&window) {
            self.inner.destroy_context(old);
        }
        self.create_context(window, allowed);
        if let Some(spot) = prev_spot {
            self.set_spot(window, spot.x, spot.y);
        }
        if was_focused && allowed {
            self.focus(window);
        }
    }

    /// Feeds an XCB `KeyPress`/`KeyRelease` into Xlib's `XFilterEvent`. Returns `true` if XIM
    /// consumed the key event.
    pub(crate) fn filter_key_event(&mut self, ev: &KeyPressEvent, pressed: bool) -> bool {
        self.inner.sync_im_lifecycle();
        if !self.is_ime_allowed(ev.event) {
            return false;
        }
        let mut xev = XEvent {
            key: XKeyEvent {
                type_: if pressed { ffi::KeyPress } else { ffi::KeyRelease },
                serial: std::ffi::c_ulong::from(ev.sequence),
                send_event: 0,
                display: self.inner.display,
                window: ffi::Window::from(ev.event),
                root: ffi::Window::from(ev.root),
                subwindow: ffi::Window::from(ev.child),
                time: std::ffi::c_ulong::from(ev.time),
                x: c_int::from(ev.event_x),
                y: c_int::from(ev.event_y),
                x_root: c_int::from(ev.root_x),
                y_root: c_int::from(ev.root_y),
                state: u32::from(u16::from(ev.state)),
                keycode: u32::from(ev.detail),
                same_screen: c_int::from(ev.same_screen),
            },
        };
        // SAFETY: `xev` is an initialized `XKeyEvent` bound to `self.inner.display`.
        let filtered =
            unsafe { (self.inner.xlib.XFilterEvent)(&mut xev, ffi::Window::from(ev.event)) != 0 };
        if filtered {
            // SAFETY: `self.inner.display` is live.
            unsafe { (self.inner.xlib.XFlush)(self.inner.display) };
        }
        self.inner.sync_im_lifecycle();
        filtered
    }

    /// Drains all queued Xlib XIM events (`_XIM_PROTOCOL`, preedit callbacks, committed text, and
    /// replayed keys).
    pub(crate) fn drain_xim_events(&mut self) -> Vec<XimDrainedEvent> {
        self.inner.sync_im_lifecycle();
        let mut out = Vec::new();
        // SAFETY: `self.inner.display` is a live `Display*`.
        while unsafe { (self.inner.xlib.XPending)(self.inner.display) } > 0 {
            let mut xev = XEvent::default();
            // SAFETY: `XPending > 0` guarantees `XNextEvent` reads without blocking.
            unsafe { (self.inner.xlib.XNextEvent)(self.inner.display, &mut xev) };
            // SAFETY: Reading `xev.type_` is always valid for any `XEvent` union variant.
            let ty = unsafe { xev.type_ };
            if ty == ffi::KeyPress || ty == ffi::KeyRelease {
                // SAFETY: `ty` is `KeyPress` or `KeyRelease`, so `xev.key` is active.
                let mut key = unsafe { xev.key };
                let win = key.window as u32;
                if ty == ffi::KeyPress && key.keycode == 0 {
                    if let Some(Some(ctx)) = self.inner.contexts.get(&win) {
                        if ctx.is_allowed() {
                            let text = ctx.lookup_utf8(&self.inner.xlib, &mut key);
                            if !text.is_empty() {
                                out.push(XimDrainedEvent::Commit(win, text));
                            }
                        }
                    }
                } else {
                    out.push(XimDrainedEvent::ReplayedKey {
                        window: win,
                        keycode: key.keycode,
                        pressed: ty == ffi::KeyPress,
                    });
                }
            } else {
                // SAFETY: Passing non-key XIM protocol events to `XFilterEvent`.
                unsafe { (self.inner.xlib.XFilterEvent)(&mut xev, 0) };
            }
            self.inner.sync_im_lifecycle();
        }
        out
    }
}

impl Drop for XimManager {
    fn drop(&mut self) {
        self.inner.sync_im_lifecycle();
        let cb_ptr = self.inner.cb_state_ptr();
        // SAFETY: Unregister instantiate callback before closing IM/Display.
        unsafe {
            (self.inner.xlib.XUnregisterIMInstantiateCallback)(
                self.inner.display,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                Some(im_instantiate_cb),
                cb_ptr,
            );
        }
        // Retain each `ImeContext` (and its boxed `PreeditClientData`) until AFTER `XDestroyIC`
        // returns, then drop it cleanly.
        let contexts = std::mem::take(&mut self.inner.contexts);
        for (_, ctx) in contexts {
            if let Some(ic) = ctx {
                self.inner.destroy_context(ic);
            }
        }
        if let Some(im) = self.inner.im.take() {
            if !self.inner.is_destroyed
                && !self.inner.cb_state.im_destroyed.load(Ordering::Acquire)
            {
                // SAFETY: `im` is live and all its XICs have been destroyed above.
                unsafe { (self.inner.xlib.XCloseIM)(im) };
            }
        }
        // SAFETY: `self.inner.display` is uniquely owned by `XimManager` and closed once here.
        unsafe { (self.inner.xlib.XCloseDisplay)(self.inner.display) };
        // `self.inner.cb_state` drops last, after all Xlib handles and callbacks are gone.
    }
}