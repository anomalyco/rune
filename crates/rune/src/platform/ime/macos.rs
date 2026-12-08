//! macOS: through the vendored winit's `NSTextInputClient` (`platform::macos::set_ime_text`
//! and the rest), which reads `setMarkedText:`'s clause attributes and answers `selectedRange`
//! and `attributedSubstringForProposedRange:` from the text published here. Also hooks
//! `WinitView`'s `keyDown:` and `insertText:replacementRange:` so text an input method inserts
//! directly without marked text (such as full-width CJK punctuation `，` for `,`) arrives as
//! `Ime::Commit` instead of falling through as the raw ASCII key.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use objc2::{ClassType, msg_send, runtime::{AnyClass, AnyObject, Bool, Imp, Sel}, sel};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
use objc2_foundation::{NSAttributedString, NSRange, NSString};
use winit::platform::macos::{OptionAsAlt, WindowExtMacOS};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::{DirectCommit, KeyDown, MacosImeSlot, MacosImeSyncOp};
use crate::edit::{Clause, ImeText};

type KeyDownImp = unsafe extern "C" fn(*mut AnyObject, Sel, *mut NSEvent);
type InsertTextImp = unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, NSRange);

static HOOKED: AtomicBool = AtomicBool::new(false);
static ORIG_KEY_DOWN: OnceLock<usize> = OnceLock::new();
static ORIG_INSERT_TEXT: OnceLock<usize> = OnceLock::new();

thread_local! {
    /// Owning `ns_view` pointer and byte start offset for winit's global `ime_text` slot.
    static SLOT: Cell<MacosImeSlot> = const { Cell::new(MacosImeSlot::Idle) };
    static DIRECT: RefCell<DirectCommit> = const { RefCell::new(DirectCommit::new()) };
    /// Views (`ns_view` pointer) that currently have a non-`None` `OptionAsAlt` mode.
    static OPTION_AS_ALT: RefCell<HashMap<usize, crate::OptionAsAlt>> = RefCell::new(HashMap::new());
}

struct KeyDownGuard;

impl Drop for KeyDownGuard {
    fn drop(&mut self) {
        DIRECT.with_borrow_mut(DirectCommit::end);
    }
}

fn raw_view(window: &winit::window::Window) -> Option<*mut AnyObject> {
    let Ok(handle) = window.window_handle() else { return None };
    let RawWindowHandle::AppKit(h) = handle.as_raw() else { return None };
    Some(h.ns_view.as_ptr().cast::<AnyObject>())
}

fn view_ptr(window: &winit::window::Window) -> Option<usize> {
    raw_view(window).map(|view| view as usize)
}

/// Queries the view's live hosting window (`NSWindow` or reparented `NSPanel`) for `isKeyWindow`.
pub(super) fn view_is_key(view: *mut AnyObject) -> bool {
    if view.is_null() {
        return false;
    }
    // SAFETY: `view` is a live `NSView` (or test stub) responding to `window`, returning its
    // hosting `NSWindow`/`NSPanel` (or nil), which responds to `isKeyWindow` with `BOOL`.
    unsafe {
        let ns_window: *mut AnyObject = msg_send![view, window];
        if ns_window.is_null() {
            return false;
        }
        let key: Bool = msg_send![ns_window, isKeyWindow];
        key.as_bool()
    }
}

/// Asks `view`'s `NSTextInputContext` to discard any active marked text without waking AppKit's
/// lazy `inputContext` when `hasMarkedText` is `NO` (which otherwise costs ~15,000 µs on a new
/// window's first frame). Returns `true` when `discardMarkedText` was invoked.
pub(super) fn discard_marked_text(view: *mut AnyObject) -> bool {
    if view.is_null() {
        return false;
    }
    // SAFETY: `view` is a live `NSView` (or test stub) on the main thread; `hasMarkedText`
    // returns `BOOL`, `inputContext` returns an `NSTextInputContext` or nil, and
    // `discardMarkedText` takes no arguments.
    unsafe {
        let responds: Bool = msg_send![view, respondsToSelector: sel!(hasMarkedText)];
        if responds.as_bool() {
            let marked: Bool = msg_send![view, hasMarkedText];
            if !marked.as_bool() {
                return false;
            }
        }
        let context: *mut AnyObject = msg_send![view, inputContext];
        if context.is_null() {
            return false;
        }
        let () = msg_send![context, discardMarkedText];
        true
    }
}

fn clear_pending_clauses() {
    let _clauses = winit::platform::macos::take_ime_clauses("");
}

fn clear_pending_replacement() {
    let _replacement = winit::platform::macos::take_ime_replacement();
}

fn apply_sync_op(op: MacosImeSyncOp) {
    match op {
        MacosImeSyncOp::Ignore => {}
        MacosImeSyncOp::Set { text, selection, owner_changed } => {
            if owner_changed {
                clear_pending_clauses();
                clear_pending_replacement();
            }
            winit::platform::macos::set_ime_text(Some((text, selection)));
        }
        MacosImeSyncOp::Clear { clear_clauses } => {
            winit::platform::macos::set_ime_text(None);
            clear_pending_replacement();
            if clear_clauses {
                clear_pending_clauses();
            }
        }
    }
}

fn install() {
    if HOOKED.load(Ordering::Acquire) { return; }
    let Some(class) = AnyClass::get(c"WinitView") else { return };
    let (Some(kd), Some(it)) = (
        class.instance_method(sel!(keyDown:)),
        class.instance_method(sel!(insertText:replacementRange:)),
    ) else { return };
    if HOOKED.swap(true, Ordering::AcqRel) { return; }
    // SAFETY: `WinitView` directly defines both selectors with these exact Objective-C ABIs,
    // and both replacements forward to the original IMPs saved here.
    unsafe {
        let orig_kd = kd.set_implementation(std::mem::transmute::<KeyDownImp, Imp>(key_down));
        ORIG_KEY_DOWN.set(orig_kd as usize).ok();
        let orig_it = it.set_implementation(std::mem::transmute::<InsertTextImp, Imp>(insert_text));
        ORIG_INSERT_TEXT.set(orig_it as usize).ok();
    }
}

fn extract_string(string: *mut AnyObject) -> Option<String> {
    if string.is_null() { return None; }
    // SAFETY: AppKit passes an `NSString` or `NSAttributedString` to `insertText:replacementRange:`.
    unsafe {
        let is_attributed: Bool = msg_send![string, isKindOfClass: NSAttributedString::class()];
        if is_attributed.as_bool() {
            let attr = &*(string as *const NSAttributedString);
            return Some(attr.string().to_string());
        }
        let is_string: Bool = msg_send![string, isKindOfClass: NSString::class()];
        if is_string.as_bool() {
            let s = &*(string as *const NSString);
            return Some(s.to_string());
        }
    }
    None
}

unsafe extern "C" fn key_down(this: *mut AnyObject, sel: Sel, event: *mut NSEvent) {
    let Some(&orig) = ORIG_KEY_DOWN.get() else { return };
    let view = this as usize;
    let key_down = (!event.is_null()).then(|| {
        // SAFETY: `event` is a non-null `NSEvent` passed by AppKit on the main thread.
        let ev = unsafe { &*event };
        if ev.r#type() != NSEventType::KeyDown { return None; }
        let flags = ev.modifierFlags();
        let alt = flags.contains(NSEventModifierFlags::Option);
        let mode = OPTION_AS_ALT.with_borrow(|views| {
            views.get(&view).copied().unwrap_or(crate::OptionAsAlt::None)
        });
        let option_as_alt = super::option_as_alt_matches(mode, alt, flags.bits());
        Some(KeyDown {
            view,
            chars: ev.characters().map(|s| s.to_string()),
            chars_ignoring_mods: ev.charactersIgnoringModifiers().map(|s| s.to_string()),
            ctrl: flags.contains(NSEventModifierFlags::Control),
            cmd: flags.contains(NSEventModifierFlags::Command),
            alt,
            option_as_alt,
        })
    }).flatten();
    let _guard = key_down.map(|kd| {
        DIRECT.with_borrow_mut(|d| d.begin(kd));
        KeyDownGuard
    });
    // SAFETY: `orig` is the original `-[WinitView keyDown:]` IMP with the exact same ABI.
    let original: KeyDownImp = unsafe { std::mem::transmute(orig) };
    // SAFETY: forwards the exact `this`, `sel`, and `event` received from AppKit.
    unsafe { original(this, sel, event) };
}

unsafe extern "C" fn insert_text(
    this: *mut AnyObject,
    sel: Sel,
    string: *mut AnyObject,
    replacement_range: NSRange,
) {
    let Some(&orig) = ORIG_INSERT_TEXT.get() else { return };
    // Check marked text before winit's `insertText:` runs.
    // SAFETY: `this` is a live `WinitView` on the main thread, implementing `NSTextInputClient`.
    let has_marked_text: bool = unsafe { msg_send![this, hasMarkedText] };
    let inserted = (!has_marked_text).then(|| extract_string(string)).flatten();
    // SAFETY: `orig` is the original `-[WinitView insertText:replacementRange:]` IMP.
    let original: InsertTextImp = unsafe { std::mem::transmute(orig) };
    // SAFETY: forwards the exact arguments received from AppKit.
    unsafe { original(this, sel, string, replacement_range) };
    if let Some(text) = inserted {
        DIRECT.with_borrow_mut(|d| d.record_insert(this as usize, false, &text));
    }
}

fn from_winit_option_as_alt(opt: OptionAsAlt) -> crate::OptionAsAlt {
    match opt {
        OptionAsAlt::None => crate::OptionAsAlt::None,
        OptionAsAlt::OnlyLeft => crate::OptionAsAlt::Left,
        OptionAsAlt::OnlyRight => crate::OptionAsAlt::Right,
        OptionAsAlt::Both => crate::OptionAsAlt::Both,
    }
}

pub(super) fn sync_for_view(view: usize, is_key: bool, text: Option<ImeText>) {
    let op = SLOT.with(|cell| {
        let mut slot = cell.get();
        let op = slot.sync(view, is_key, text);
        cell.set(slot);
        op
    });
    apply_sync_op(op);
}

pub(super) fn release_view(view: usize) {
    let op = SLOT.with(|cell| {
        let mut slot = cell.get();
        let op = slot.release(view);
        cell.set(slot);
        op
    });
    apply_sync_op(op);
}

pub(super) fn take_clauses_for_view(view: usize, is_key: bool, preedit: &str) -> Vec<Clause> {
    if !SLOT.with(|cell| cell.get().can_take_clauses(view, is_key)) {
        return Vec::new();
    }
    winit::platform::macos::take_ime_clauses(preedit).into_iter().map(|(range, target)| {
        let clause = Clause::new(range);
        if target { clause.target() } else { clause }
    }).collect()
}

pub(super) fn take_select_for_view(view: usize) -> Option<Range<usize>> {
    let start = SLOT.with(|cell| cell.get().select_start(view))?;
    winit::platform::macos::take_ime_replacement()
        .and_then(|r| Some(start.checked_add(r.start)?..start.checked_add(r.end)?))
}

#[cfg(test)]
pub(super) fn current_slot() -> MacosImeSlot {
    SLOT.with(Cell::get)
}

#[cfg(test)]
pub(super) fn reset_slot() {
    SLOT.with(|cell| cell.set(MacosImeSlot::Idle));
    winit::platform::macos::set_ime_text(None);
    clear_pending_clauses();
    clear_pending_replacement();
}

pub(crate) fn sync(window: &winit::window::Window, text: Option<ImeText>) {
    install();
    let Some(view) = raw_view(window) else { return };
    let key = view as usize;
    let mode = from_winit_option_as_alt(window.option_as_alt());
    OPTION_AS_ALT.with_borrow_mut(|views| {
        if mode == crate::OptionAsAlt::None {
            views.remove(&key);
        } else {
            views.insert(key, mode);
        }
    });
    sync_for_view(key, view_is_key(view), text);
}

pub(crate) fn take_clauses(window: &winit::window::Window, preedit: &str) -> Vec<Clause> {
    let Some(view) = raw_view(window) else { return Vec::new() };
    take_clauses_for_view(view as usize, view_is_key(view), preedit)
}

pub(crate) fn take_select(window: &winit::window::Window) -> Option<Range<usize>> {
    let view = view_ptr(window)?;
    take_select_for_view(view)
}

pub(crate) fn take_direct_commit(window: &winit::window::Window) -> Option<String> {
    let view = view_ptr(window)?;
    DIRECT.with_borrow_mut(|d| d.take(view))
}
