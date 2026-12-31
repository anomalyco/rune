//! Bounded UI-thread event mailbox, `NSEvent` local/global monitors, and parent `NSWindow`
//! lifecycle notification observers for macOS `PopupHost`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ptr::NonNull;
use std::rc::Rc;

use rune_objc::app_kit::{
    NSEvent, NSEventMask, NSEventModifierFlags, NSEventPhase, NSEventType, NSWindow,
    NSWindowDidChangeBackingPropertiesNotification, NSWindowDidResignKeyNotification,
    NSWindowWillCloseNotification,
};
use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread};
use rune_objc::{AnyObject, NSString, RcBlock, Retained, Weak, autoreleasepool};

use super::geometry::{
    AppKitRect, appkit_screen_point_to_local, appkit_window_point_to_local, macos_wheel_input,
};
use super::panel::ns_rect_to_appkit;
use crate::popup::mac_keyboard::{MacKeyInput, MacModifierFlags, MacPopupKeyFocus};
use crate::popup::{BackendEvent, BackendKeyEvent, PopupId, sanitize_scale_factor};
use crate::{GesturePhase, Mods, PointerButton};

/// Maximum queued backend events per macOS `PopupHost` to keep memory strictly bounded.
const MAX_PENDING_EVENTS: usize = 512;

/// AppKit `NSEventModifierFlagCapsLock` bit mask (`1 << 16`).
const MAC_MOD_CAPS_LOCK_BIT: usize = 1 << 16;
/// AppKit `NSEventModifierFlagNumericPad` bit mask (`1 << 21`).
const MAC_MOD_NUMERIC_PAD_BIT: usize = 1 << 21;

/// Live hit-test entry for an open native popup panel (ordered bottom-to-top in z-order).
#[doc(hidden)] pub struct PanelHitEntry {
    pub id: PopupId,
    pub window_number: isize,
    pub window: Weak<NSWindow>,
    pub passive: bool,
    pub grabbed: bool,
    pub dismiss_on_escape: bool,
}

impl PanelHitEntry {
    fn current_frame(&self) -> Option<AppKitRect> {
        let win = self.window.load()?;
        Some(ns_rect_to_appkit(win.frame()))
    }
}

/// Shared UI-thread event mailbox read by [`super::backend::MacPopupBackend::drain_events`] and
/// populated by AppKit monitors and parent notifications.
#[derive(Default)]
#[doc(hidden)] pub struct MacPopupMailbox {
    events: VecDeque<BackendEvent>,
    panels: Vec<PanelHitEntry>,
    key_focus: MacPopupKeyFocus,
    hovered: Option<PopupId>,
    captured: Option<(PopupId, PointerButton)>,
    next_serial: u32,
    waker: Option<Rc<dyn Fn()>>,
}

impl MacPopupMailbox {
    #[doc(hidden)] pub fn set_waker(&mut self, waker: Option<Rc<dyn Fn()>>) {
        self.waker = waker;
    }

    pub(super) fn cloned_waker(&self) -> Option<Rc<dyn Fn()>> {
        self.waker.clone()
    }

    #[doc(hidden)] pub fn next_serial(&mut self) -> u32 {
        self.next_serial = self.next_serial.wrapping_add(1).max(1);
        self.next_serial
    }

    #[doc(hidden)] pub fn push(&mut self, event: BackendEvent) {
        if self.events.len() >= MAX_PENDING_EVENTS {
            let _ = self.events.pop_front();
        }
        self.events.push_back(event);
    }

    #[doc(hidden)] pub fn wake(&self) {
        if let Some(waker) = &self.waker {
            waker();
        }
    }

    #[doc(hidden)] pub fn drain(&mut self) -> Vec<BackendEvent> {
        let out: Vec<BackendEvent> = self.events.drain(..).collect();
        if self.events.capacity() > 64 {
            self.events.shrink_to(16);
        }
        out
    }

    fn push_focus_changes(&mut self, changes: Vec<(PopupId, bool)>) {
        for (id, focused) in changes {
            self.push(BackendEvent::KeyboardFocus { id, focused });
        }
    }

    #[doc(hidden)] pub fn register_panel(&mut self, entry: PanelHitEntry) {
        let id = entry.id;
        let passive = entry.passive;
        let grabbed = entry.grabbed;
        let dismiss_on_escape = entry.dismiss_on_escape;
        self.panels.retain(|p| p.id != id);
        self.panels.push(entry);
        let changes = self
            .key_focus
            .on_panel_shown(id, passive, grabbed, dismiss_on_escape);
        if !changes.is_empty() {
            self.push_focus_changes(changes);
            self.wake();
        }
    }

    #[doc(hidden)] pub fn unregister_panel(&mut self, id: PopupId) {
        self.panels.retain(|p| p.id != id);
        if self.hovered == Some(id) {
            self.hovered = None;
        }
        if self.captured.is_some_and(|(cid, _)| cid == id) {
            self.captured = None;
        }
        let changes = self.key_focus.on_panel_closed(id);
        if !changes.is_empty() {
            self.push_focus_changes(changes);
            self.wake();
        }
    }

    #[doc(hidden)] pub fn has_live_panels(&self) -> bool {
        !self.panels.is_empty()
    }

    #[doc(hidden)] pub fn panel_ids(&self) -> Vec<PopupId> {
        self.panels.iter().map(|p| p.id).collect()
    }

    fn hit_by_window_number(&self, window_number: isize) -> Option<&PanelHitEntry> {
        self.panels
            .iter()
            .rev()
            .find(|p| !p.passive && p.window_number == window_number)
    }

    fn hit_by_screen_point(&self, screen_x: f64, screen_y: f64) -> Option<(PopupId, f32, f32)> {
        for entry in self.panels.iter().rev() {
            if entry.passive {
                continue;
            }
            let Some(frame) = entry.current_frame() else {
                continue;
            };
            if frame.contains_point(screen_x, screen_y) {
                let (lx, ly) = appkit_screen_point_to_local(screen_x, screen_y, frame);
                return Some((entry.id, lx, ly));
            }
        }
        None
    }

    fn clear_all(&mut self) {
        self.panels.clear();
        self.key_focus.clear_all();
        self.hovered = None;
        self.captured = None;
    }
}

fn decode_mac_flags(flags: NSEventModifierFlags) -> MacModifierFlags {
    MacModifierFlags {
        shift: flags.contains(NSEventModifierFlags::Shift),
        ctrl: flags.contains(NSEventModifierFlags::Control),
        option: flags.contains(NSEventModifierFlags::Option),
        command: flags.contains(NSEventModifierFlags::Command),
        caps_lock: (flags.bits() & MAC_MOD_CAPS_LOCK_BIT) != 0,
        num_lock: (flags.bits() & MAC_MOD_NUMERIC_PAD_BIT) != 0,
    }
}

fn decode_mods(flags: NSEventModifierFlags) -> Mods {
    decode_mac_flags(flags).to_mods_and_state().0
}

fn decode_wheel_phase(event: &NSEvent) -> (GesturePhase, bool) {
    let p = event.phase().unwrap_or(NSEventPhase::None);
    let m = event.momentum_phase().unwrap_or(NSEventPhase::None);
    let active = if p != NSEventPhase::None { p } else { m };
    if active.contains(NSEventPhase::Cancelled) {
        (GesturePhase::Ended, true)
    } else if active.contains(NSEventPhase::Ended) {
        (GesturePhase::Ended, false)
    } else if active.contains(NSEventPhase::Began) {
        (GesturePhase::Began, false)
    } else {
        (GesturePhase::Moved, false)
    }
}

fn pointer_button_for_event(
    kind: NSEventType,
    button_number: isize,
) -> Option<(PointerButton, bool)> {
    match kind {
        NSEventType::LeftMouseDown => Some((PointerButton::Primary, true)),
        NSEventType::LeftMouseUp => Some((PointerButton::Primary, false)),
        NSEventType::RightMouseDown => Some((PointerButton::Secondary, true)),
        NSEventType::RightMouseUp => Some((PointerButton::Secondary, false)),
        NSEventType::OtherMouseDown => Some((other_pointer_button(button_number), true)),
        NSEventType::OtherMouseUp => Some((other_pointer_button(button_number), false)),
        _ => None,
    }
}

fn other_pointer_button(button_number: isize) -> PointerButton {
    match button_number {
        2 => PointerButton::Middle,
        3 => PointerButton::Back,
        4 => PointerButton::Forward,
        n => PointerButton::Other(n.clamp(0, u16::MAX as isize) as u16),
    }
}

/// Processes one local AppKit `NSEvent` on the main thread; returns `true` when the event was
/// consumed by a popup panel and should not propagate further.
fn handle_local_event(mailbox: &Rc<RefCell<MacPopupMailbox>>, event: &NSEvent) -> bool {
    let kind = event.event_type();
    let mut wake = false;
    let mut consume = false;

    let mut mb = mailbox.borrow_mut();
    if !mb.has_live_panels() {
        return false;
    }

    match kind {
        NSEventType::MouseMoved
        | NSEventType::LeftMouseDragged
        | NSEventType::RightMouseDragged
        | NSEventType::OtherMouseDragged => {
            let screen_pt = NSEvent::mouse_location();
            if let Some((cap_id, _)) = mb.captured {
                if let Some(frame) = mb
                    .panels
                    .iter()
                    .find(|p| p.id == cap_id)
                    .and_then(PanelHitEntry::current_frame)
                {
                    let (lx, ly) = appkit_screen_point_to_local(screen_pt.x, screen_pt.y, frame);
                    mb.push(BackendEvent::PointerMotion {
                        id: cap_id,
                        x: lx,
                        y: ly,
                    });
                    wake = true;
                    consume = true;
                }
            } else if let Some((hit_id, lx, ly)) = mb.hit_by_screen_point(screen_pt.x, screen_pt.y)
            {
                let prev = mb.hovered;
                if prev != Some(hit_id) {
                    if let Some(prev_id) = prev {
                        mb.push(BackendEvent::PointerLeave { id: prev_id });
                    }
                    mb.hovered = Some(hit_id);
                    mb.push(BackendEvent::PointerEnter {
                        id: hit_id,
                        x: lx,
                        y: ly,
                    });
                } else {
                    mb.push(BackendEvent::PointerMotion {
                        id: hit_id,
                        x: lx,
                        y: ly,
                    });
                }
                wake = true;
            } else if let Some(prev_id) = mb.hovered.take() {
                mb.push(BackendEvent::PointerLeave { id: prev_id });
                wake = true;
            }
        }

        NSEventType::LeftMouseDown
        | NSEventType::LeftMouseUp
        | NSEventType::RightMouseDown
        | NSEventType::RightMouseUp
        | NSEventType::OtherMouseDown
        | NSEventType::OtherMouseUp => {
            let Some((button, pressed)) = event
                .button_number()
                .and_then(|n| pointer_button_for_event(kind, n))
            else {
                return false;
            };
            let ev_win = event.window();
            let matched = ev_win
                .as_deref()
                .and_then(|w| mb.hit_by_window_number(w.window_number()).map(|e| (e.id, w)));

            if let Some((id, win)) = matched {
                let pt = event.location_in_window();
                let (lx, ly) = appkit_window_point_to_local(pt.x, pt.y, win.frame().size.height);
                if pressed {
                    mb.captured = Some((id, button));
                    mb.hovered = Some(id);
                    let focus_changes = mb.key_focus.on_panel_pointer_down(id);
                    mb.push_focus_changes(focus_changes);
                } else if mb.captured == Some((id, button)) {
                    mb.captured = None;
                }
                let serial = mb.next_serial();
                mb.push(BackendEvent::PointerButton {
                    id,
                    seat: 0,
                    serial,
                    button,
                    pressed,
                    x: lx,
                    y: ly,
                });
                wake = true;
                consume = true;
            } else if !pressed
                && let Some((cap_id, cap_btn)) = mb.captured
                && cap_btn == button
            {
                mb.captured = None;
                let screen_pt = NSEvent::mouse_location();
                let (lx, ly) = mb
                    .panels
                    .iter()
                    .find(|p| p.id == cap_id)
                    .and_then(PanelHitEntry::current_frame)
                    .map_or((0.0, 0.0), |f| {
                        appkit_screen_point_to_local(screen_pt.x, screen_pt.y, f)
                    });
                let serial = mb.next_serial();
                mb.push(BackendEvent::PointerButton {
                    id: cap_id,
                    seat: 0,
                    serial,
                    button,
                    pressed: false,
                    x: lx,
                    y: ly,
                });
                wake = true;
                consume = true;
            } else if pressed {
                // Click landed outside every open popup panel: release virtual popup keyboard
                // focus and notify `PopupHost` without swallowing the event so the parent window
                // keeps normal interaction.
                let focus_changes = mb.key_focus.on_outside_pointer_press();
                mb.push_focus_changes(focus_changes);
                mb.push(BackendEvent::OutsidePointerPress);
                wake = true;
            }
        }

        NSEventType::ScrollWheel => {
            let screen_pt = NSEvent::mouse_location();
            if let Some((hit_id, lx, ly)) = mb.hit_by_screen_point(screen_pt.x, screen_pt.y) {
                let mods = decode_mods(event.modifier_flags());
                let (phase, cancelled) = decode_wheel_phase(event);
                let wheel = macos_wheel_input(
                    event.scrolling_delta_x().unwrap_or(0.0),
                    event.scrolling_delta_y().unwrap_or(0.0),
                    event.has_precise_scrolling_deltas().unwrap_or(false),
                    mods,
                    phase,
                    cancelled,
                );
                mb.push(BackendEvent::PointerWheel {
                    id: hit_id,
                    x: lx,
                    y: ly,
                    wheel,
                });
                wake = true;
                consume = true;
            }
        }

        NSEventType::KeyDown | NSEventType::KeyUp => {
            let Some(key_code) = event.key_code() else {
                return false;
            };
            let pressed = kind == NSEventType::KeyDown;
            let repeat = pressed && event.is_a_repeat().unwrap_or(false);
            let mac_mods = decode_mac_flags(event.modifier_flags());
            let chars = event.characters().map(|s| s.to_string_utf8());
            let unmod = event.characters_ignoring_modifiers().map(|s| s.to_string_utf8());
            if let Some(routed) = mb.key_focus.route_key(MacKeyInput {
                key_code,
                mods: mac_mods,
                characters: chars.as_deref(),
                characters_ignoring_modifiers: unmod.as_deref(),
                pressed,
                repeat,
            }) {
                let serial = if pressed && !repeat {
                    mb.next_serial()
                } else {
                    0
                };
                mb.push(BackendEvent::KeyboardKey(Box::new(BackendKeyEvent {
                    id: routed.target,
                    seat: 0,
                    serial,
                    physical: routed.translated.physical,
                    logical: routed.translated.logical,
                    text: routed.translated.text,
                    consumed_mods: routed.translated.consumed_mods,
                    logical_modifier: routed.translated.logical_modifier,
                    mods: routed.translated.mods,
                    modifier_state: routed.translated.modifier_state,
                    pressed,
                    repeat,
                })));
                wake = true;
                consume = routed.consume_event;
            }
        }

        NSEventType::FlagsChanged => {
            let mac_mods = decode_mac_flags(event.modifier_flags());
            if let Some((target_id, mods, modifier_state)) = mb.key_focus.route_modifiers(mac_mods)
            {
                mb.push(BackendEvent::KeyboardModifiers {
                    id: target_id,
                    mods,
                    modifier_state,
                });
                wake = true;
            }
        }

        _ => {}
    }

    if wake {
        mb.wake();
    }
    consume
}

/// Active AppKit local + global `NSEvent` monitors installed only while at least one popup panel
/// is open. Removed automatically on [`Drop`].
#[doc(hidden)] pub struct MacPopupMonitors {
    tokens: Vec<Retained<AnyObject>>,
}

impl MacPopupMonitors {
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn install(mailbox: Rc<RefCell<MacPopupMailbox>>) -> Self {
        let local_mask = NSEventMask::MouseMoved
            | NSEventMask::LeftMouseDown
            | NSEventMask::LeftMouseUp
            | NSEventMask::RightMouseDown
            | NSEventMask::RightMouseUp
            | NSEventMask::OtherMouseDown
            | NSEventMask::OtherMouseUp
            | NSEventMask::LeftMouseDragged
            | NSEventMask::RightMouseDragged
            | NSEventMask::OtherMouseDragged
            | NSEventMask::ScrollWheel
            | NSEventMask::KeyDown
            | NSEventMask::KeyUp
            | NSEventMask::FlagsChanged;
        let global_mask =
            NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::OtherMouseDown;

        let local_mailbox = mailbox.clone();
        let local_block = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
            let consumed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if !NSThread::is_main_thread() {
                    return false;
                }
                // SAFETY: AppKit passes a live `NSEvent` on the main thread for the duration of
                // the monitor callback.
                let ev = unsafe { event.as_ref() };
                handle_local_event(&local_mailbox, ev)
            }))
            .unwrap_or(false);
            if consumed {
                std::ptr::null_mut()
            } else {
                event.as_ptr()
            }
        });

        let global_block = RcBlock::new(move |_event: NonNull<NSEvent>| {
            drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || {
                    let mut mb = mailbox.borrow_mut();
                    if mb.has_live_panels() {
                        let focus_changes = mb.key_focus.on_outside_pointer_press();
                        mb.push_focus_changes(focus_changes);
                        mb.push(BackendEvent::OutsidePointerPress);
                        mb.wake();
                    }
                },
            )));
        });

        let mut tokens = Vec::with_capacity(2);
        // SAFETY: `global_block` captures only main-thread `'static` state and is removed in `Drop`.
        let global_token = unsafe { NSEvent::add_global_monitor(global_mask, &global_block) };
        tokens.extend(global_token);
        // SAFETY: `local_block` either returns the live incoming `event` pointer unchanged or null
        // to consume popup-targeted events; AppKit copies the block and `Drop` removes the token.
        let local_token = unsafe { NSEvent::add_local_monitor(local_mask, &local_block) };
        tokens.extend(local_token);
        Self { tokens }
    }
}

impl Drop for MacPopupMonitors {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        for token in &self.tokens {
            // SAFETY: each token was returned by `NSEvent::add_*_monitor` and is removed once on main.
            unsafe { NSEvent::remove_monitor(token) };
        }
    }
}

/// Parent `NSWindow` notification observers (`NSWindowWillCloseNotification` and
/// `NSWindowDidChangeBackingPropertiesNotification`) removed on rebind or host shutdown.
#[doc(hidden)] pub struct ParentWindowObservers {
    observers: Vec<Retained<AnyObject>>,
}

impl ParentWindowObservers {
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn install(
        parent: &Retained<NSWindow>,
        mailbox: Rc<RefCell<MacPopupMailbox>>,
    ) -> Self {
        let center = NSNotificationCenter::default_center();
        let object = parent.as_any_object();
        let mut observers = Vec::with_capacity(3);

        // 1. Parent window closing -> dismiss all popups cleanly before `NSWindow` deallocates.
        // SAFETY: `NSWindowWillCloseNotification` is an immutable AppKit `NSString *` static.
        if let Some(name) = unsafe { NSString::retain_ptr(NSWindowWillCloseNotification) } {
            let mb = mailbox.clone();
            let block = RcBlock::new(move |_: NonNull<NSNotification>| {
                drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || {
                        let mut guard = mb.borrow_mut();
                        if guard.has_live_panels() {
                            guard.clear_all();
                            guard.push(BackendEvent::DisplayLost);
                            guard.wake();
                        }
                    },
                )));
            });
            let token = autoreleasepool(|| {
                // SAFETY: `object` is a live `NSWindow`, AppKit posts window notifications on the
                // main thread, and the returned token is retained and removed in `Drop`.
                unsafe { center.add_observer_for_name(Some(&name), Some(object), None, &block) }
            });
            observers.push(token);
        }

        // 2. Parent window resigned key (another window or app took focus) -> release virtual
        //    popup keyboard focus and notify `PopupHost` to dismiss popups opting into
        //    `dismiss_on_parent_deactivate`. Note: `RunePopupPanel` never becomes key window, so
        //    interacting with our own popups never triggers this notification.
        // SAFETY: `NSWindowDidResignKeyNotification` is an immutable AppKit `NSString *` static.
        if let Some(name) = unsafe { NSString::retain_ptr(NSWindowDidResignKeyNotification) } {
            let mb = mailbox.clone();
            let block = RcBlock::new(move |_: NonNull<NSNotification>| {
                drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || {
                        let mut guard = mb.borrow_mut();
                        if guard.has_live_panels() {
                            let focus_changes = guard.key_focus.on_parent_deactivated();
                            guard.push_focus_changes(focus_changes);
                            guard.push(BackendEvent::ParentDeactivated);
                            guard.wake();
                        }
                    },
                )));
            });
            let token = autoreleasepool(|| {
                // SAFETY: `object` is a live `NSWindow`, AppKit posts window notifications on the
                // main thread, and the returned token is retained and removed in `Drop`.
                unsafe { center.add_observer_for_name(Some(&name), Some(object), None, &block) }
            });
            observers.push(token);
        }

        // 3. Parent backing scale change -> propagate exact Retina `backingScaleFactor` to open popups.
        // SAFETY: `NSWindowDidChangeBackingPropertiesNotification` is an immutable AppKit static.
        let name = unsafe { NSString::retain_ptr(NSWindowDidChangeBackingPropertiesNotification) };
        if let Some(name) = name {
            let weak_parent = Weak::from_retained(parent);
            let block = RcBlock::new(move |_: NonNull<NSNotification>| {
                drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || {
                        let Some(win) = weak_parent.load() else {
                            return;
                        };
                        let scale = sanitize_scale_factor(win.backing_scale_factor() as f32);
                        let mut guard = mailbox.borrow_mut();
                        let ids = guard.panel_ids();
                        if !ids.is_empty() {
                            for id in ids {
                                guard.push(BackendEvent::PreferredScale {
                                    id,
                                    scale_factor: scale,
                                });
                            }
                            guard.wake();
                        }
                    },
                )));
            });
            let token = autoreleasepool(|| {
                // SAFETY: `object` is a live `NSWindow`, AppKit posts window notifications on the
                // main thread, and the returned token is retained and removed in `Drop`.
                unsafe { center.add_observer_for_name(Some(&name), Some(object), None, &block) }
            });
            observers.push(token);
        }

        Self { observers }
    }
}

impl Drop for ParentWindowObservers {
    fn drop(&mut self) {
        if self.observers.is_empty() {
            return;
        }
        let center = NSNotificationCenter::default_center();
        for token in &self.observers {
            center.remove_observer(token);
        }
    }
}
