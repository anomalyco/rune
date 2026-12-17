//! Native pop-up and context menus. A handler asks with [`Tx::popup_menu`](crate::Tx::popup_menu); once the handler's
//! frame is done the window opens the menu, and the callback runs with the picked item's id, or
//! `None` when the menu is dismissed. The answer goes through the same path as
//! [`Runtime::update`], so it commits on the next frame.
//!
//! - macOS: an `NSMenu` popped up in the window's view, overlays included. Rune keeps drawing
//!   while the menu tracks: frames, display-link pacing and animations keep running.
//! - Windows: a `TrackPopupMenuEx` menu owned by the window, light or dark as the window's
//!   content is. It drops down below an element anchor, as Windows menus do, and Rune keeps
//!   drawing while it tracks: frames, wakes, timers and overlays.
//! - Other platforms: [`popup_menu_supported`] is false and the callback gets `None` at once.
//! - Headless runs: the menu stays open in `--tree` (`popupMenu`) until a script's
//!   `{"type": "menu-pick", "id": "dark"}` or `{"type": "menu-cancel"}` answers it.

use std::cell::RefCell;
use std::rc::Rc;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use std::sync::Arc;

#[cfg(test)]
use serde_json::json;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use winit::window::Window;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::runtime::Waker;
#[cfg(test)]
use crate::{PointerPress, Runtime, Shortcut, Tx};

pub(crate) use rune_el::popup_menu::field;
pub(crate) use rune_el::popup_menu::menu;
pub(crate) use rune_el::popup_menu::request;
pub(crate) use rune_el::popup_menu::selection;
pub(crate) use rune_el::popup_menu::style;
pub use field::{FieldMenuContext, FieldMenuRequest};
pub use menu::{PopupEntry, PopupItem, PopupMenu};
pub use request::PopupMenuRequest;
pub use selection::SelectionMenuContext;
pub use style::PopupMenuStyle;

#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
mod macos;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
use macos as host;
#[cfg(all(target_os = "macos", not(target_arch = "wasm32")))]
pub(crate) fn will_suppress_left_mouse_down(event: &rune_objc::app_kit::NSEvent) -> bool {
    popup_menu_hooks().is_some_and(|h| (h.will_suppress_left_mouse_down)(event))
}
#[cfg(all(feature = "desktop-shell", target_os = "windows"))]
mod win32;
#[cfg(all(feature = "desktop-shell", target_os = "windows"))]
use win32 as host;
#[cfg(all(feature = "desktop-shell", target_os = "windows"))]
pub(crate) use win32::{Turns, enter_menu_loop, layout, turns};
#[cfg(all(not(feature = "desktop-shell"), target_os = "windows"))]
#[allow(dead_code)]
mod win32 {
    pub(crate) struct MenuLoopGuard;
    pub(crate) struct Turns;
    #[inline(always)]
    pub(crate) fn enter_menu_loop() -> Option<MenuLoopGuard> { Some(MenuLoopGuard) }
    #[inline(always)]
    pub(crate) fn turns(_: rune_win32::Win32::Foundation::HWND) -> Turns { Turns }
    #[inline(always)]
    pub(crate) fn layout() -> rune_win32::Win32::UI::WindowsAndMessaging::TRACK_POPUP_MENU_FLAGS { 0 }
}
#[cfg(all(not(feature = "desktop-shell"), target_os = "windows"))]
pub(crate) use win32::{Turns, enter_menu_loop, layout, turns};

/// Platforms without native menus: nothing opens, so every request answers `None` at once.
#[cfg(not(all(feature = "desktop-shell", any(target_os = "macos", target_os = "windows"))))]
mod host {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    use super::{Arc, Rc, Session, Show, Waker, Window};
    pub(super) const SUPPORTED: bool = false;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    pub(super) type Tracking = ();
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    pub(super) fn show(_: &Arc<Window>, _: Show, _: bool, _: Rc<Session>, _: Option<Waker>) -> bool { false }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    pub(super) fn stop(_: Tracking) {}
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    pub(super) fn start(_: Waker) {}
}

/// Whether this platform shows native pop-up menus (macOS and Windows). Where it doesn't,
/// [`Tx::popup_menu`](crate::Tx::popup_menu) calls back with `None` straight away, so an app can draw its own menu
/// instead.
pub fn popup_menu_supported() -> bool { host::SUPPORTED }

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(clippy::type_complexity)]
struct PopupMenuHooks {
    answer: fn(&mut Presenter, &mut crate::runtime::RuntimeCore, &mut dyn crate::runtime::AppDriver) -> bool,
    open: fn(&mut Presenter, &mut crate::runtime::RuntimeCore, &mut dyn crate::runtime::AppDriver, Option<&Arc<Window>>, bool) -> bool,
    cancel: fn(&mut Presenter, &mut crate::runtime::RuntimeCore, &mut dyn crate::runtime::AppDriver),
    stop: fn(&mut Presenter),
    #[cfg(target_os = "macos")]
    will_suppress_left_mouse_down: fn(&rune_objc::app_kit::NSEvent) -> bool,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
static POPUP_MENU_HOOK: crate::runtime::hooks::HookSlot<PopupMenuHooks> = crate::runtime::hooks::HookSlot::new();

/// Registers the native pop-up menu host hooks on first `PopupMenu` or `Tx::popup_menu*` use.
#[inline]
pub(crate) fn register_popup_menu() {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    if POPUP_MENU_HOOK.get().is_none() { register_popup_menu_cold(); }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
fn new_presenter_impl(
    wake: Waker,
) -> Box<dyn crate::overlay::runtime_hooks::shell_presenters::PopupMenuPresenter> {
    Box::new(Presenter::new(wake))
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cold]
#[inline(never)]
fn register_popup_menu_cold() {
    rune_render::layers::register_layer_isolation();
    crate::overlay::runtime_hooks::shell_presenters::register_popup_menu_host(
        crate::overlay::runtime_hooks::shell_presenters::PopupMenuHostHooks {
            start: host::start,
            new_presenter: new_presenter_impl,
        },
    );
    POPUP_MENU_HOOK.register(PopupMenuHooks {
        answer: Presenter::answer_core_impl, open: Presenter::open_core_impl,
        cancel: Presenter::cancel_core_impl, stop: Presenter::stop_impl,
        #[cfg(all(feature = "desktop-shell", target_os = "macos"))]
        will_suppress_left_mouse_down: macos::will_suppress_left_mouse_down,
        #[cfg(all(not(feature = "desktop-shell"), target_os = "macos"))]
        will_suppress_left_mouse_down: |_| false,
    });
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(always)]
fn popup_menu_hooks() -> Option<&'static PopupMenuHooks> {
    if let Some(h) = POPUP_MENU_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::popup_menu_used() {
        register_popup_menu_cold();
        return POPUP_MENU_HOOK.get();
    }
    None
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn popup_menu_hook_registered() -> bool {
    POPUP_MENU_HOOK.get().is_some() || crate::el::used::popup_menu_used()
}

pub use rune_el::popup_menu::{PopupAnchor, PopupMenuError};
pub(crate) use rune_el::popup_menu::Request;

pub(crate) use rune_el::popup_menu::Show;

/// Where one native menu is. The presenter holds no session while it's closed; a handed-over
/// menu is `Opening` until the platform puts it up, `Open` while it tracks, and ends
/// `Resolved` with its answer, or `Cancelled` when its window goes away first. A cancelled
/// menu never opens (or stops tracking), and its answer is dropped.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
pub(crate) enum Phase {
    #[default]
    Opening,
    /// Up. `tracking` is the platform's hold on the menu while its loop runs, to stop it.
    Open { tracking: Option<host::Tracking> },
    /// Closed with `picked`. `pointer`: where the pointer was over the window as it closed, in
    /// window points, for a platform that sends no pointer move until the pointer moves again.
    Resolved { picked: Option<String>, pointer: Option<(f32, f32)> },
    Cancelled,
}

/// One native menu, from the host handing it over until its answer is read.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
pub(crate) struct Session {
    phase: RefCell<Phase>,
}

// Only macOS and Windows open menus; elsewhere every request answers `None` before a session.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
impl Session {
    /// `Opening` → `Open`, as the menu comes up. False when it was cancelled first.
    pub(crate) fn begin(&self) -> bool {
        let mut phase = self.phase.borrow_mut();
        if !matches!(*phase, Phase::Opening) { return false; }
        *phase = Phase::Open { tracking: None };
        true
    }

    /// The menu's tracking loop starts (`Some`) or returns (`None`).
    pub(crate) fn tracking(&self, menu: Option<host::Tracking>) {
        if let Phase::Open { tracking } = &mut *self.phase.borrow_mut() { *tracking = menu; }
    }

    /// `Opening` or `Open` → `Resolved`: the menu closed with `picked`, the pointer at
    /// `pointer`. False, and the answer dropped, when it was cancelled first.
    pub(crate) fn resolve(&self, picked: Option<String>, pointer: Option<(f32, f32)>) -> bool {
        let mut phase = self.phase.borrow_mut();
        if !matches!(*phase, Phase::Opening | Phase::Open { .. }) { return false; }
        *phase = Phase::Resolved { picked, pointer };
        true
    }

    /// Any phase → `Cancelled`. The menu to stop, when its loop was tracking.
    pub(crate) fn cancel(&self) -> Option<host::Tracking> {
        match self.phase.replace(Phase::Cancelled) {
            Phase::Open { tracking } => tracking,
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn is_cancelled(&self) -> bool { matches!(*self.phase.borrow(), Phase::Cancelled) }

    /// The answer of a `Resolved` menu, and where the pointer was, once: the session is
    /// `Cancelled` after.
    #[allow(clippy::type_complexity)]
    fn take_answer(&self) -> Option<(Option<String>, Option<(f32, f32)>)> {
        let mut phase = self.phase.borrow_mut();
        match std::mem::replace(&mut *phase, Phase::Cancelled) {
            Phase::Resolved { picked, pointer } => Some((picked, pointer)),
            other => {
                *phase = other;
                None
            }
        }
    }
}

/// One window's native menu: opens what its runtime asks for, and hands the answer back after
/// `wake` brings the host to its inbox.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
pub(crate) struct Presenter {
    /// Type-erased `Rc<Session>` so dropping an unused `Presenter` never generates drop glue
    /// referencing `Session`, `Phase`, or platform tracking handles (`popup_menu::macos::Tracking`).
    session: Option<Box<dyn std::any::Any>>,
    wake: Option<Waker>,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl Presenter {
    pub(crate) fn new(wake: Waker) -> Self { Self { session: None, wake: Some(wake) } }

    pub(crate) fn connect(&mut self, wake: Waker) { self.wake = Some(wake); }

    /// Runs the callback of a menu that closed since the last event. True when one ran. The
    /// pointer the menu released is back where the menu left it, so a click that doesn't move
    /// it first still lands.
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn answer<S: 'static>(&mut self, rt: &mut Runtime<S>) -> bool {
        let (core, mut app) = rt.split_mut();
        self.answer_core(core, &mut app)
    }

    #[inline]
    pub(crate) fn answer_core(&mut self, rt: &mut crate::runtime::RuntimeCore, app: &mut dyn crate::runtime::AppDriver) -> bool {
        let Some(h) = popup_menu_hooks() else {
            return false;
        };
        (h.answer)(self, rt, app)
    }

    fn answer_core_impl(&mut self, rt: &mut crate::runtime::RuntimeCore, app: &mut dyn crate::runtime::AppDriver) -> bool {
        let Some((picked, pointer)) = self
            .session
            .as_ref()
            .and_then(|s| s.downcast_ref::<Rc<Session>>())
            .and_then(|s| s.take_answer())
        else {
            return false;
        };
        self.session = None;
        if let Err(error) = rt.resolve_popup(app, picked.as_deref()) {
            eprintln!("rune: {error}");
            rt.resolve_popup(app, None).ok();
        }
        // In window points; mapped through the optional pointer transform or zoom.
        if let Some((x, y)) = pointer
            && rt.pointer().is_none()
            && let Some((vx, vy)) = rt.map_window_point(app, x, y)
        {
            rt.pointer_move(app, vx, vy);
        }
        true
    }

    /// Opens the runtime's next menu over `window`. Without a shown window or native menus the
    /// callback gets `None` at once. With `paints`, a menu anchored to an element waits while
    /// the runtime has changes to commit, so the next frame places it from the new layout.
    /// True when the window should draw: a callback ran, the pointer was released, or a menu
    /// waits for that frame.
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn open<S: 'static>(&mut self, rt: &mut Runtime<S>, window: Option<&Arc<Window>>, paints: bool) -> bool {
        let (core, mut app) = rt.split_mut();
        self.open_core(core, &mut app, window, paints)
    }

    #[inline]
    pub(crate) fn open_core(&mut self, rt: &mut crate::runtime::RuntimeCore, app: &mut dyn crate::runtime::AppDriver, window: Option<&Arc<Window>>, paints: bool) -> bool {
        let Some(h) = popup_menu_hooks() else {
            return false;
        };
        (h.open)(self, rt, app, window, paints)
    }

    fn open_core_impl(&mut self, rt: &mut crate::runtime::RuntimeCore, app: &mut dyn crate::runtime::AppDriver, window: Option<&Arc<Window>>, paints: bool) -> bool {
        if rt.popup_menu_fallback_active(app) {
            if window.is_none() {
                if rt.popup_menu().is_some() {
                    rt.cancel_popups(app);
                    return true;
                }
                return false;
            }
            if paints && rt.popup_waits_for_layout() { return true; }
            return rt.deliver_popup_menu_fallback_from_host(app);
        }
        let mut redraw = false;
        loop {
            if window.is_some() && paints && rt.popup_waits_for_layout() { return true; }
            let Some(show) = rt.take_popup() else { return redraw };
            redraw = true;
            if let (Some(show), Some(window)) = (show, window) {
                // Match an opaque root fill when present; otherwise honor the window's effective ColorScheme.
                let dark = rt.surface_dark();
                let session = Rc::new(Session::default());
                if host::show(window, show, dark, session.clone(), self.wake.clone()) {
                    self.session = Some(Box::new(session));
                    return true;
                }
            }
            rt.resolve_popup(app, None).ok();
        }
    }

    /// The window is going away (hidden, closed or quitting): the open menu stops tracking and
    /// every request still waiting is answered `None`, while its state is alive. An answer the
    /// cancelled menu gives later is dropped.
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn cancel<S: 'static>(&mut self, rt: &mut Runtime<S>) {
        let (core, mut app) = rt.split_mut();
        self.cancel_core(core, &mut app);
    }

    #[inline]
    pub(crate) fn cancel_core(&mut self, rt: &mut crate::runtime::RuntimeCore, app: &mut dyn crate::runtime::AppDriver) {
        let Some(h) = popup_menu_hooks() else {
            return;
        };
        (h.cancel)(self, rt, app);
    }

    fn cancel_core_impl(&mut self, rt: &mut crate::runtime::RuntimeCore, app: &mut dyn crate::runtime::AppDriver) {
        self.stop_impl();
        rt.cancel_popups(app);
    }

    /// Stops any active native menu tracking session after the runtime's pending pop-up has
    /// already been resolved synthetically (for example via `--inspect-socket`).
    #[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)), allow(dead_code))]
    pub(crate) fn dismiss(&mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        if self.session.is_none() {
            return;
        }
        if let Some(h) = popup_menu_hooks() {
            (h.stop)(self);
        }
    }

    fn stop_impl(&mut self) {
        let Some(session) = self.session.take().and_then(|s| s.downcast::<Rc<Session>>().ok()) else {
            return;
        };
        if let Some(menu) = session.cancel() {
            host::stop(menu);
        }
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl Drop for Presenter {
    fn drop(&mut self) { self.stop(); }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl crate::overlay::runtime_hooks::shell_presenters::PopupMenuPresenter for Presenter {
    #[inline]
    fn answer_core(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        app: &mut dyn crate::runtime::AppDriver,
    ) -> bool {
        Self::answer_core(self, rt, app)
    }

    #[inline]
    fn open_core(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        app: &mut dyn crate::runtime::AppDriver,
        window: Option<&Arc<Window>>,
        paints: bool,
    ) -> bool {
        Self::open_core(self, rt, app, window, paints)
    }

    #[inline]
    fn cancel_core(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        app: &mut dyn crate::runtime::AppDriver,
    ) {
        Self::cancel_core(self, rt, app);
    }

    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test
    ))]
    #[inline]
    fn dismiss(&mut self) {
        Self::dismiss(self);
    }
}

#[cfg(all(feature = "desktop-shell", target_os = "windows"))]
pub(super) fn pending_turn() -> Option<Waker> {
    crate::overlay::runtime_hooks::shell_presenters::pending_popup_turn()
}

#[cfg(test)]
mod tests;
