//! Optional X11 XIM manager (persistent XIC across `set_ime_allowed`, IM reconnect
//! preserving `allowed_windows`/`focused_windows`, zero `x11-dl`, zero callback aliasing).

#![allow(unsafe_code)]

pub(crate) mod context;
pub(crate) mod ffi;
pub(crate) mod method;

use std::ffi::{CStr, CString, c_int, c_short, c_void};
use std::os::fd::RawFd;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};

use rune_core::{FxHashMap, FxHashSet};
use rune_x11::xproto::KeyPressEvent;

use self::context::{AllowTransition, ImeContext};
use self::ffi::{
    Display, XEvent, XIM, XIMCallback, XIMPreeditCallbacks, XIMPreeditNone, XIMPreeditNothing,
    XIMStatusNone, XIMStatusNothing, XIMStyle, XIMStyles, XKeyEvent, XPointer, XlibFfi,
};
use self::method::{
    ModifierCandidate, env_candidates, instantiate_modifier, should_reconnect_on_instantiate,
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
    Ime(u32, ImeEvent),
    Commit(u32, String),
    ReplayedKey { window: u32, keycode: u32, pressed: bool, state: u16, time: u32 },
}

/// Extracts the low 16-bit X11/XKB `KeyPressEvent.state` mask from an Xlib `XKeyEvent.state`,
/// discarding IM-private upper bits (such as IBus bits 24–25) while preserving modifiers (`0..=7`)
/// and XKB layout group bits (`13..=14`).
#[inline]
pub(crate) fn x11_key_state_from_xlib(state: u32) -> u16 {
    state as u16
}

/// Independently heap-owned atomic flags touched by Xlib IM destroy/instantiate callbacks.
///
/// Never mutably borrowed across FFI calls, eliminating any risk of reentrant `&mut` aliasing.
struct XimCallbackState {
    im_destroyed: AtomicBool,
    im_instantiate_requested: AtomicBool,
}

struct OpenedIm {
    im: XIM,
    preedit_style: XIMStyle,
    none_style: XIMStyle,
    is_fallback: bool,
}

struct XimInner {
    xlib: XlibFfi,
    display: *mut Display,
    im: Option<XIM>,
    preedit_style: XIMStyle,
    none_style: XIMStyle,
    is_fallback: bool,
    primary_modifier: Option<CString>,
    instantiate_registered: bool,
    contexts: FxHashMap<u32, Option<ImeContext>>,
    focused_windows: FxHashSet<u32>,
    allowed_windows: FxHashSet<u32>,
    event_sender: Sender<(u32, ImeEvent)>,
    is_destroyed: bool,
    destroy_cb: XIMCallback,
    /// Raw-owned via `Box::into_raw` (avoiding `Box` `noalias` invalidation on move) and reclaimed
    /// after `XCloseDisplay` so callback `client_data` pointers stay valid for every Xlib call.
    cb_state: NonNull<XimCallbackState>,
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
        self.cb_state.as_ptr().cast()
    }

    fn cb_state(&self) -> &XimCallbackState {
        // SAFETY: `cb_state` is allocated via `Box::into_raw` in `XimManager::new`, only accessed
        // through shared atomic fields, and reclaimed once after `XCloseDisplay` in `Drop`.
        unsafe { self.cb_state.as_ref() }
    }

    fn register_instantiate_cb(&mut self) {
        if self.instantiate_registered {
            return;
        }
        let Some(ref modifier) = self.primary_modifier else {
            return;
        };
        let cb_ptr = self.cb_state_ptr();
        // SAFETY: `modifier` is NUL-terminated, `self.display` is live, and `cb_state` is
        // heap-pinned for the lifetime of `XimManager` and unregistered before drop. Skip
        // registration when `XSetLocaleModifiers` returns NULL so we never bind to a stale
        // previously active modifier.
        let ok = unsafe {
            if (self.xlib.XSetLocaleModifiers)(modifier.as_ptr()).is_null() {
                crate::diag_log!(
                    warn,
                    "X11 XIM: XSetLocaleModifiers rejected {:?}; skipping instantiate callback",
                    modifier
                );
                0
            } else {
                (self.xlib.XRegisterIMInstantiateCallback)(
                    self.display,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    Some(im_instantiate_cb),
                    cb_ptr,
                )
            }
        };
        if ok != 0 {
            self.instantiate_registered = true;
        }
    }

    fn unregister_instantiate_cb(&mut self) {
        if !self.instantiate_registered {
            return;
        }
        let cb_ptr = self.cb_state_ptr();
        // SAFETY: Restore the same locale modifier used during registration (if present) so Xlib
        // unregisters the matching callback while `self.display` and `cb_state` remain live. Skip
        // unregistering if `XSetLocaleModifiers` returns NULL rather than targeting a stale modifier.
        let unregistered = unsafe {
            let modifier_ok = match self.primary_modifier {
                Some(ref modifier) => !(self.xlib.XSetLocaleModifiers)(modifier.as_ptr()).is_null(),
                None => true,
            };
            if modifier_ok {
                (self.xlib.XUnregisterIMInstantiateCallback)(
                    self.display,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    Some(im_instantiate_cb),
                    cb_ptr,
                );
            }
            modifier_ok
        };
        if unregistered {
            self.instantiate_registered = false;
        }
    }

    fn try_open_modifier(&self, modifier: &str) -> Option<XIM> {
        let cmod = CString::new(modifier).ok()?;
        // SAFETY: `cmod` is a valid NUL-terminated C string and `self.display` is live. Return
        // `None` when `XSetLocaleModifiers` returns NULL so Xlib's previous modifier is not opened
        // and misclassified as `modifier`.
        unsafe {
            if (self.xlib.XSetLocaleModifiers)(cmod.as_ptr()).is_null() {
                return None;
            }
            let im = (self.xlib.XOpenIM)(
                self.display,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            (!im.is_null()).then_some(im)
        }
    }

    fn open_im(&mut self, candidates: &[ModifierCandidate], primary_only: bool) -> Option<OpenedIm> {
        for candidate in candidates.iter().filter(|c| !c.is_fallback) {
            if let Some(im) = self.try_open_modifier(&candidate.modifier) {
                let (preedit_style, none_style) = self.pick_styles(im);
                return Some(OpenedIm { im, preedit_style, none_style, is_fallback: false });
            }
        }
        // Register the instantiate callback against the primary modifier BEFORE switching locale
        // modifiers to a fallback IM (`@im=local` / `@im=none`), because Xlib binds the callback
        // to the modifiers active at registration time.
        self.register_instantiate_cb();
        if primary_only {
            return None;
        }
        for candidate in candidates.iter().filter(|c| c.is_fallback) {
            if let Some(im) = self.try_open_modifier(&candidate.modifier) {
                let (preedit_style, none_style) = self.pick_styles(im);
                crate::diag_log!(
                    warn,
                    "X11 XIM fell back to {:?} (preferred modifier unavailable)",
                    candidate.modifier
                );
                return Some(OpenedIm { im, preedit_style, none_style, is_fallback: true });
            }
        }
        crate::diag_log!(warn, "X11 XIM failed to open any input method");
        None
    }

    fn pick_styles(&self, im: XIM) -> (XIMStyle, XIMStyle) {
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
        let nothing = XIMPreeditNothing | XIMStatusNothing;
        let mut preedit = nothing;
        let mut none = nothing;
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
                    preedit = s;
                }
                if let Some(&s) = slice
                    .iter()
                    .find(|&&s| (s & XIMPreeditNone) != 0 && (s & XIMStatusNone) != 0)
                {
                    none = s;
                }
            }
            // SAFETY: `styles_ptr` was allocated by Xlib and freed via `XFree`.
            unsafe { (self.xlib.XFree)(styles_ptr.cast()) };
        }
        (preedit, none)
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
        if self.cb_state().im_destroyed.swap(false, Ordering::AcqRel) {
            self.im = None;
            self.is_destroyed = true;
            self.is_fallback = false;
            for ctx in self.contexts.values_mut() {
                // Server already tore down IM; drop Rust wrappers without calling `XDestroyIC`.
                *ctx = None;
            }
            self.register_instantiate_cb();
            // SAFETY: `self.display` is live.
            unsafe { (self.xlib.XFlush)(self.display) };
        }
        if self.cb_state().im_instantiate_requested.swap(false, Ordering::AcqRel)
            && should_reconnect_on_instantiate(
                self.im.is_some(),
                self.is_destroyed,
                self.is_fallback,
            )
        {
            let primary_only = self.im.is_some() && !self.is_destroyed && self.is_fallback;
            self.reconnect_im(primary_only);
        }
    }

    fn reconnect_im(&mut self, primary_only: bool) {
        if primary_only && self.primary_modifier.is_none() {
            return;
        }
        let candidates = env_candidates();
        let Some(opened) = self.open_im(&candidates, primary_only) else {
            return;
        };
        let old_im = self.im;
        let old_was_live =
            !self.is_destroyed && !self.cb_state().im_destroyed.load(Ordering::Acquire);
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
        if let Some(prev_im) = old_im {
            if old_was_live && !self.cb_state().im_destroyed.load(Ordering::Acquire) {
                // SAFETY: `prev_im` is a live `XIM` and all of its `XIC`s were destroyed above.
                unsafe { (self.xlib.XCloseIM)(prev_im) };
            }
        }
        if !opened.is_fallback {
            self.unregister_instantiate_cb();
        }
        // Any destroy flag raised above belonged to the retired IM; `opened.im` has no callback yet.
        self.cb_state().im_destroyed.store(false, Ordering::Release);
        self.install_destroy_cb(opened.im);
        self.im = Some(opened.im);
        self.preedit_style = opened.preedit_style;
        self.none_style = opened.none_style;
        self.is_fallback = opened.is_fallback;
        self.is_destroyed = false;

        let mut rebuilt = FxHashMap::with_capacity_and_hasher(windows.len(), Default::default());
        for (window, old_spot) in windows {
            // Read permission from `allowed_windows` independently of XIC existence so IM
            // reconnects after `set_ime_allowed(false)` never re-enable IME on a password field.
            let is_allowed = self.allowed_windows.contains(&window);
            let mut ctx = ImeContext::new(
                &self.xlib,
                opened.im,
                window,
                is_allowed,
                self.preedit_style,
                self.none_style,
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

    /// Destroys `ctx`'s XIC BEFORE dropping `ctx` (and freeing its raw `PreeditClientData`), so
    /// Xlib preedit callbacks invoked during `XDestroyIC` always see valid client data.
    fn destroy_context(&self, ctx: ImeContext) {
        if !self.is_destroyed
            && self.im.is_some()
            && !self.cb_state().im_destroyed.load(Ordering::Acquire)
            && !ctx.ic.is_null()
        {
            // SAFETY: `ctx.ic` is a live `XIC` owned by `self.im`, and `ctx`'s raw
            // `PreeditClientData` allocation stays live (without `Box` retagging) until
            // `XDestroyIC` returns and `ctx` drops.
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
        let Some(xlib) = XlibFfi::load() else {
            crate::diag_log!(warn, "X11 XIM disabled: failed to load libX11.so.6");
            return None;
        };
        // SAFETY: `XInitThreads` initializes Xlib locking before any other Xlib call; `setlocale`
        // reads and copies the prior `LC_CTYPE` string before applying `""`, and restores the
        // saved string if `XSupportsLocale` reports the locale unsupported.
        let display = unsafe {
            (xlib.XInitThreads)();
            let prev_ptr = libc::setlocale(libc::LC_CTYPE, ptr::null());
            let prev_locale =
                if prev_ptr.is_null() { None } else { Some(CStr::from_ptr(prev_ptr).to_owned()) };
            libc::setlocale(libc::LC_CTYPE, c"".as_ptr());
            if (xlib.XSupportsLocale)() == 0 {
                crate::diag_log!(
                    warn,
                    "X11 XIM: current LC_CTYPE locale is unsupported by libX11; restoring previous locale"
                );
                if let Some(ref prev) = prev_locale {
                    libc::setlocale(libc::LC_CTYPE, prev.as_ptr());
                }
            }
            (xlib.XSetErrorHandler)(Some(silent_x_error_handler));
            // Serialize with `XcbConn::connect`: Xlib connects through `libxcb` and `libXau`'s
            // unsynchronized `XauFileName` buffer when `XAUTHORITY` is unset.
            rune_x11::with_connect_lock(|| (xlib.XOpenDisplay)(ptr::null()))
        };
        if display.is_null() {
            crate::diag_log!(warn, "X11 XIM disabled: XOpenDisplay failed");
            return None;
        }
        let candidates = env_candidates();
        let primary_modifier =
            instantiate_modifier(&candidates).and_then(|m| CString::new(m).ok());
        let (event_tx, event_rx) = mpsc::channel();
        let cb_state_raw = Box::into_raw(Box::new(XimCallbackState {
            im_destroyed: AtomicBool::new(false),
            im_instantiate_requested: AtomicBool::new(false),
        }));
        // SAFETY: `Box::into_raw` always returns a non-null, properly aligned pointer.
        let cb_state = unsafe { NonNull::new_unchecked(cb_state_raw) };
        let nothing = XIMPreeditNothing | XIMStatusNothing;
        let mut inner = XimInner {
            xlib,
            display,
            im: None,
            preedit_style: nothing,
            none_style: nothing,
            is_fallback: false,
            primary_modifier,
            instantiate_registered: false,
            contexts: FxHashMap::default(),
            focused_windows: FxHashSet::default(),
            allowed_windows: FxHashSet::default(),
            event_sender: event_tx,
            is_destroyed: true,
            destroy_cb: XIMCallback { client_data: ptr::null_mut(), callback: None },
            cb_state,
        };
        inner.reconnect_im(false);
        // SAFETY: `inner.display` is live; flush any instantiate-callback registration even if
        // no IM could be opened immediately.
        unsafe { (inner.xlib.XFlush)(inner.display) };
        Some(Self { inner, event_rx })
    }

    pub(crate) fn fd(&self) -> RawFd {
        // SAFETY: `self.inner.display` is a live `Display*`.
        unsafe { (self.inner.xlib.XConnectionNumber)(self.inner.display) }
    }

    /// Returns whether Xlib already holds buffered events for the XIM `Display*` in userspace.
    pub(crate) fn has_queued_events(&self) -> bool {
        // SAFETY: `self.inner.display` is a live `Display*`.
        unsafe { (self.inner.xlib.XEventsQueued)(self.inner.display, ffi::QUEUED_ALREADY) > 0 }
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
                self.inner.none_style,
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
            || self.inner.cb_state().im_destroyed.load(Ordering::Acquire)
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

    /// Toggles IME permission for `window`, preserving any IME-capable `XIC` across
    /// `set_ime_allowed(false/true)` (`Xutf8ResetIC` + `XUnsetICFocus`/`XSetICFocus`) so `fcitx5`
    /// keeps the user's active input method even without `XIMPreeditCallbacks`.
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
            match ctx.allow_transition(allowed) {
                AllowTransition::Unchanged => return,
                AllowTransition::Reuse => {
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
                AllowTransition::Recreate => {}
            }
        }

        let prev_spot = self.inner.contexts.get(&window)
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
                send_event: c_int::from((ev.response_type & 0x80) != 0),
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
    /// replayed keys), passing every event through `XFilterEvent` so Xlib clears fabricated-event
    /// state and emits any pending `XIM_SYNC_REPLY` before flushing.
    pub(crate) fn drain_xim_events(&mut self) -> Vec<XimDrainedEvent> {
        self.inner.sync_im_lifecycle();
        let mut out = Vec::new();
        out.extend(self.event_rx.try_iter().map(|(w, ev)| XimDrainedEvent::Ime(w, ev)));
        let mut processed = false;
        // SAFETY: `self.inner.display` is a live `Display*`.
        while unsafe { (self.inner.xlib.XPending)(self.inner.display) } > 0 {
            processed = true;
            let mut xev = XEvent::default();
            // SAFETY: `XPending > 0` guarantees `XNextEvent` reads without blocking.
            unsafe { (self.inner.xlib.XNextEvent)(self.inner.display, &mut xev) };
            // SAFETY: `xev` was populated by `XNextEvent` on `self.inner.display`; passing `0`
            // tells Xlib to route against `xev.xany.window`. Every event (including replayed
            // `KeyPress`/`KeyRelease` from `XPutBackEvent`) must pass through `XFilterEvent` so
            // Xlib clears `IS_FABRICATED`/`fabricated_serial` and queues `XIM_SYNC_REPLY`.
            let filtered = unsafe { (self.inner.xlib.XFilterEvent)(&mut xev, 0) != 0 };
            if filtered {
                self.inner.sync_im_lifecycle();
                out.extend(self.event_rx.try_iter().map(|(w, ev)| XimDrainedEvent::Ime(w, ev)));
                continue;
            }
            out.extend(self.event_rx.try_iter().map(|(w, ev)| XimDrainedEvent::Ime(w, ev)));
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
                } else if key.keycode != 0 {
                    out.push(XimDrainedEvent::ReplayedKey {
                        window: win,
                        keycode: key.keycode,
                        pressed: ty == ffi::KeyPress,
                        state: x11_key_state_from_xlib(key.state), time: key.time as u32,
                    });
                }
            }
            self.inner.sync_im_lifecycle();
            out.extend(self.event_rx.try_iter().map(|(w, ev)| XimDrainedEvent::Ime(w, ev)));
        }
        if processed {
            // SAFETY: `self.inner.display` is a live `Display*`; flush any queued `XIM_SYNC_REPLY`
            // or protocol reply packets before the event loop sleeps in `poll()`.
            unsafe { (self.inner.xlib.XFlush)(self.inner.display) };
        }
        out
    }
}

impl Drop for XimManager {
    fn drop(&mut self) {
        self.inner.unregister_instantiate_cb();
        // Retain each `ImeContext` (and its raw `PreeditClientData`) until AFTER `XDestroyIC`
        // returns, then drop it cleanly.
        let contexts = std::mem::take(&mut self.inner.contexts);
        for (_, ctx) in contexts {
            if let Some(ic) = ctx {
                self.inner.destroy_context(ic);
            }
        }
        if let Some(im) = self.inner.im.take() {
            if !self.inner.is_destroyed
                && !self.inner.cb_state().im_destroyed.load(Ordering::Acquire)
            {
                // SAFETY: `im` is live and all its XICs have been destroyed above.
                unsafe { (self.inner.xlib.XCloseIM)(im) };
            }
        }
        // SAFETY: `self.inner.display` is uniquely owned by `XimManager` and closed once here.
        unsafe { (self.inner.xlib.XCloseDisplay)(self.inner.display) };
        // SAFETY: `cb_state` came from `Box::into_raw` in `XimManager::new`, is reclaimed once
        // here, and all Xlib handles and callbacks referencing it are gone after `XCloseDisplay`.
        unsafe { drop(Box::from_raw(self.inner.cb_state.as_ptr())) };
    }
}