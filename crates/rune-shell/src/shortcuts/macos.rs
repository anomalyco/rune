//! Carbon hotkeys do not require Accessibility or Input Monitoring permission and deliver both
//! `kEventHotKeyPressed` and `kEventHotKeyReleased`.
//!
//! Modifier double-press installs `NSEvent` global and local monitors lazily when a double-press
//! registration is active (`NSEventMaskFlagsChanged` works globally without Accessibility
//! permission; `NSEventMaskKeyDown` cancels double-presses when another key is typed in-app, and
//! globally when Accessibility/Input Monitoring is granted).

#![allow(unsafe_code)]

use super::{
    Backend, DoublePress, Shortcut, ShortcutError, ShortcutId, Sink,
    double_tap::{DoubleTapBank, carbon_event_phase, macos_flags_changed},
    native_status,
    parse::*,
};
use rune_core::fx::FxHashMap;
use rune_objc::app_kit::{NSEvent, NSEventMask, NSEventType};
use rune_objc::cf::{
    CFArray, CFArrayGetTypeID, CFArrayRef, CFBoolean, CFBooleanGetTypeID, CFDictionary,
    CFDictionaryGetTypeID, CFGetTypeID, CFNumber, CFNumberGetTypeID, CFString, CFStringRef,
    CFType, CFTypeID, CFTypeRef, CfRef,
};
use rune_objc::foundation::NSThread;
use rune_objc::{AnyObject, RcBlock, Retained};
use std::{cell::RefCell, ffi::c_void, ptr::{self, NonNull}, rc::Rc};

type Ref = *mut c_void;
#[repr(C, packed(2))]
#[derive(Clone, Copy)]
struct HotKeyId { signature: u32, id: u32 }
#[repr(C, packed(2))]
struct EventType { class: u32, kind: u32 }
const SIGNATURE: u32 = u32::from_be_bytes(*b"rune");
const KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
const HOTKEY_PRESSED: u32 = 5;
const HOTKEY_RELEASED: u32 = 6;
const EXISTS: i64 = -9878;
const NOT_HANDLED: i32 = -9874;
const SHARED: u32 = 0;
// Without this flag Carbon permits another process to register the same combination.
const EXCLUSIVE: u32 = 1;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> Ref;
    fn InstallEventHandler(target: Ref, handler: unsafe extern "C" fn(Ref, Ref, Ref) -> i32, count: usize, types: *const EventType, data: Ref, out: *mut Ref) -> i32;
    fn RemoveEventHandler(handler: Ref) -> i32;
    fn RegisterEventHotKey(code: u32, mods: u32, id: HotKeyId, target: Ref, options: u32, out: *mut Ref) -> i32;
    fn UnregisterEventHotKey(hotkey: Ref) -> i32;
    fn GetEventParameter(event: Ref, name: u32, ty: u32, actual: *mut u32, size: usize, actual_size: *mut usize, data: Ref) -> i32;
    fn GetEventKind(event: Ref) -> u32;
}

struct Monitors {
    tokens: Vec<Retained<AnyObject>>,
}

impl Drop for Monitors {
    fn drop(&mut self) {
        for token in &self.tokens {
            // SAFETY: Each token came from `NSEvent` monitor registration on the main thread.
            unsafe { NSEvent::remove_monitor(token) };
        }
    }
}

struct DoubleTapState {
    sink: Sink,
    bank: RefCell<DoubleTapBank>,
}

impl DoubleTapState {
    fn handle_event(&self, event_type: NSEventType, key_code: u16, flags: u64, timestamp_secs: f64) {
        let mut emitted = Vec::new();
        {
            let mut bank = self.bank.borrow_mut();
            if bank.is_empty() { return; }
            if event_type == NSEventType::FlagsChanged {
                if let Some((modifier, is_down, other_mods)) = macos_flags_changed(key_code, flags) {
                    let at_ms = if timestamp_secs.is_finite() && timestamp_secs >= 0.0 {
                        (timestamp_secs * 1000.0) as u64
                    } else {
                        0
                    };
                    bank.on_modifier_flags(modifier, is_down, other_mods, at_ms, &mut |id, phase| emitted.push((id, phase)));
                }
            } else if event_type == NSEventType::KeyDown {
                bank.on_other_key_down(&mut |id, phase| emitted.push((id, phase)));
            }
        }
        for (id, phase) in emitted {
            (self.sink)(id, phase, None);
        }
    }
}

struct Context { sink: Sink, keys: RefCell<FxHashMap<ShortcutId, Ref>> }
#[doc(hidden)] pub struct Native {
    handler: Ref,
    context: Box<Context>,
    double_taps: Rc<DoubleTapState>,
    monitors: Option<Monitors>,
}

unsafe extern "C" fn activated(_: Ref, event: Ref, data: Ref) -> i32 {
    // SAFETY: Carbon only calls this while the installed handler and its boxed context live.
    // The application event target delivers callbacks on the registration/main thread.
    unsafe {
        let Some(phase) = carbon_event_phase(GetEventKind(event)) else { return NOT_HANDLED; };
        let mut id = HotKeyId { signature: 0, id: 0 };
        if GetEventParameter(event, u32::from_be_bytes(*b"----"), u32::from_be_bytes(*b"hkid"), ptr::null_mut(),
            std::mem::size_of::<HotKeyId>(), ptr::null_mut(), (&mut id as *mut HotKeyId).cast()) != 0 || id.signature != SIGNATURE {
            return NOT_HANDLED;
        }
        let context = &*data.cast::<Context>();
        if !context.keys.borrow().contains_key(&ShortcutId(id.id)) { return NOT_HANDLED; }
        // Never unwind across Carbon. Application handlers themselves run later, in Rune.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (context.sink)(ShortcutId(id.id), phase, None))).ok();
        0
    }
}

fn dispatch_ns_event(state: &DoubleTapState, event: NonNull<NSEvent>) {
    // SAFETY: AppKit passes a live `NSEvent` on the main thread inside monitor callbacks.
    let event = unsafe { event.as_ref() };
    let Some(key_code) = event.key_code() else { return };
    let (event_type, flags, timestamp) = (
        event.event_type(),
        event.modifier_flags().bits() as u64,
        event.timestamp(),
    );
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        state.handle_event(event_type, key_code, flags, timestamp);
    })).ok();
}

impl Native {
    #[doc(hidden)] pub fn new(sink: Sink) -> Result<Self, ShortcutError> {
        if !NSThread::is_main_thread() { return Err(ShortcutError::Backend("Carbon requires the main thread".into())); }
        let double_taps = Rc::new(DoubleTapState { sink: sink.clone(), bank: RefCell::default() });
        let mut context = Box::new(Context { sink, keys: RefCell::default() });
        let mut handler = ptr::null_mut();
        let types = [
            EventType { class: KEYBOARD, kind: HOTKEY_PRESSED },
            EventType { class: KEYBOARD, kind: HOTKEY_RELEASED },
        ];
        // SAFETY: Context's address remains stable until after RemoveEventHandler in Drop.
        native_status(unsafe { InstallEventHandler(GetApplicationEventTarget(), activated, types.len(),
            types.as_ptr(), (&mut *context as *mut Context).cast(), &mut handler) }.into(), EXISTS)?;
        Ok(Self { handler, context, double_taps, monitors: None })
    }

    fn ensure_monitors(&mut self) -> Result<(), ShortcutError> {
        if self.monitors.is_some() { return Ok(()); }
        let mut tokens = Vec::new();
        // Install FlagsChanged globally in its own monitor so it stays active even without
        // Accessibility/Input Monitoring permission; KeyDown is added in a second global monitor
        // so intervening keys in other apps cancel when permission is granted.
        for mask in [NSEventMask::FlagsChanged, NSEventMask::KeyDown] {
            let state = self.double_taps.clone();
            let block = RcBlock::new(move |event: NonNull<NSEvent>| {
                dispatch_ns_event(&state, event);
            });
            // SAFETY: `block` captures `Rc<DoubleTapState>` used strictly on the main thread;
            // AppKit copies the block and the returned token is removed in `Monitors::drop`.
            if let Some(token) = unsafe { NSEvent::add_global_monitor(mask, &block) } {
                tokens.push(token);
            }
        }
        let local_state = self.double_taps.clone();
        let local_block = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
            dispatch_ns_event(&local_state, event);
            event.as_ptr()
        });
        let local_mask = NSEventMask::FlagsChanged | NSEventMask::KeyDown;
        // SAFETY: `local_block` returns the live incoming `event` pointer; returned token is
        // retained and removed in `Monitors::drop`.
        let local = unsafe { NSEvent::add_local_monitor(local_mask, &local_block) };
        if let Some(token) = local { tokens.push(token); }
        if tokens.is_empty() {
            return Err(ShortcutError::Backend("failed to install NSEvent modifier monitors".into()));
        }
        self.monitors = Some(Monitors { tokens });
        Ok(())
    }

    fn sync_monitors(&mut self) {
        if self.double_taps.bank.borrow().is_empty() {
            self.monitors = None;
        }
    }
}

/// True when `CopySymbolicHotKeys` holds a turned-off entry for `chord` and no enabled entry on
/// the same chord. macOS can still reject `EXCLUSIVE` with `-9878` for unchecked system shortcuts
/// (such as Spotlight's ⌘Space), while allowing a `SHARED` registration.
fn disabled_only_symbolic(chord: (u32, u32), symbolic: &[((u32, u32), bool)]) -> bool {
    let mut saw_disabled = false;
    for &(entry, enabled) in symbolic {
        if entry != chord { continue; }
        if enabled { return false; }
        saw_disabled = true;
    }
    saw_disabled
}

/// Registers exclusively first so another app's exclusive hold returns `Conflict`. Only when
/// Carbon returns `EXISTS` (`-9878`) for a disabled-only symbolic hotkey does it retry once with
/// `SHARED`, keeping the success path free of `CopySymbolicHotKeys` calls.
fn register_with_fallback<T>(
    chord: (u32, u32),
    mut try_register: impl FnMut(u32) -> (i32, T),
    symbolic: impl FnOnce() -> Vec<((u32, u32), bool)>,
) -> Result<T, ShortcutError> {
    let (status, handle) = try_register(EXCLUSIVE);
    if i64::from(status) == EXISTS && disabled_only_symbolic(chord, &symbolic()) {
        let (status, handle) = try_register(SHARED);
        native_status(status.into(), EXISTS)?;
        return Ok(handle);
    }
    native_status(status.into(), EXISTS)?;
    Ok(handle)
}

fn carbon_keycode(shortcut: &Shortcut) -> Result<u32, ShortcutError> {
    keycode(shortcut.key_name()).ok_or_else(|| ShortcutError::InvalidAccelerator(shortcut.to_string()))
}

impl Backend for Native {
    fn register(&mut self, id: ShortcutId, shortcut: &Shortcut) -> Result<(), ShortcutError> {
        let code = carbon_keycode(shortcut)?;
        let mods = carbon_mods(shortcut);
        let hotkey = register_with_fallback(
            (code, mods),
            |options| {
                let mut hotkey = ptr::null_mut();
                // SAFETY: On the main thread; pointers are valid output slots and target is Carbon-owned.
                let status = unsafe { RegisterEventHotKey(code, mods, HotKeyId { signature: SIGNATURE, id: id.0 },
                    GetApplicationEventTarget(), options, &mut hotkey) };
                (status, hotkey)
            },
            symbolic_hotkeys,
        )?;
        self.context.keys.borrow_mut().insert(id, hotkey);
        Ok(())
    }

    fn register_double_press(&mut self, id: ShortcutId, trigger: DoublePress, _wants_release: bool) -> Result<(), ShortcutError> {
        self.double_taps.bank.borrow_mut().register(id, trigger)?;
        if let Err(err) = self.ensure_monitors() {
            self.double_taps.bank.borrow_mut().unregister(id).ok();
            return Err(err);
        }
        Ok(())
    }

    fn unregister(&mut self, id: ShortcutId) -> Result<(), ShortcutError> {
        if self.double_taps.bank.borrow().contains(id) {
            self.double_taps.bank.borrow_mut().unregister(id)?;
            self.sync_monitors();
            return Ok(());
        }
        let hotkey = *self.context.keys.borrow().get(&id).ok_or(ShortcutError::UnknownId)?;
        // SAFETY: This registration is owned by this backend and has not been released.
        native_status(unsafe { UnregisterEventHotKey(hotkey) }.into(), EXISTS)?;
        self.context.keys.borrow_mut().remove(&id);
        Ok(())
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        self.monitors = None;
        // SAFETY: Registrations and handler are owned here, on the app thread. Removing the
        // handler before freeing Context prevents callbacks with a dangling user-data pointer.
        unsafe {
            for (_, hotkey) in self.context.keys.get_mut().drain() { UnregisterEventHotKey(hotkey); }
            RemoveEventHandler(self.handler);
        }
    }
}

const CMD: u32 = 1 << 8;
const SHIFT_KEY: u32 = 1 << 9;
const OPTION: u32 = 1 << 11;
const CONTROL: u32 = 1 << 12;
#[doc(hidden)] pub fn carbon_mods(shortcut: &Shortcut) -> u32 {
    [(SUPER, CMD), (SHIFT, SHIFT_KEY), (ALT, OPTION), (CTRL, CONTROL)].into_iter()
        .filter(|(bit, _)| shortcut.mods & bit != 0).fold(0, |mods, (_, carbon)| mods | carbon)
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn CopySymbolicHotKeys(out: *mut CFArrayRef) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFPreferencesCopyAppValue(key: CFStringRef, application_id: CFStringRef) -> CFTypeRef;
}

/// Borrows `raw` as `&T` when non-null and its runtime `CFTypeID` matches `expected`.
///
/// # Safety
///
/// If non-null, `raw` must point to a live CoreFoundation object valid for `'a`, and `expected`
/// must be the exact `CFTypeID` for `T`.
unsafe fn cf_cast_ref<'a, T>(raw: CFTypeRef, expected: CFTypeID) -> Option<&'a T> {
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` is a verified non-null live CoreFoundation object.
    if unsafe { CFGetTypeID(raw) } != expected {
        return None;
    }
    // SAFETY: `CFGetTypeID` matched `T`, an align-1 ZST `#[repr(C)]` CoreFoundation wrapper.
    unsafe { raw.cast::<T>().as_ref() }
}

/// Default system shortcuts that can be named: (com.apple.symbolichotkeys id holding a user's
/// remapping, Carbon key code, Carbon modifiers, owner). The app switcher cannot be remapped.
const SYSTEM: &[(Option<&str>, u32, u32, &str)] = &[
    (Some("64"), 49, CMD, "Spotlight"),
    (Some("65"), 49, CMD | OPTION, "Finder search"),
    (Some("60"), 49, CONTROL, "Input Sources"),
    (Some("61"), 49, CONTROL | OPTION, "Input Sources"),
    (Some("28"), 20, CMD | SHIFT_KEY, "Screenshot"),
    (Some("29"), 20, CONTROL | CMD | SHIFT_KEY, "Screenshot"),
    (Some("30"), 21, CMD | SHIFT_KEY, "Screenshot"),
    (Some("31"), 21, CONTROL | CMD | SHIFT_KEY, "Screenshot"),
    (Some("184"), 23, CMD | SHIFT_KEY, "Screenshot"),
    (Some("32"), 126, CONTROL, "Mission Control"),
    (Some("33"), 125, CONTROL, "Mission Control"),
    (Some("79"), 123, CONTROL, "Mission Control"),
    (Some("81"), 124, CONTROL, "Mission Control"),
    (None, 48, CMD, "App Switcher"),
    (None, 48, CMD | SHIFT_KEY, "App Switcher"),
];
const MODS: u32 = CMD | SHIFT_KEY | OPTION | CONTROL;

/// An enabled macOS symbolic hotkey on this chord: its name when it is a known shortcut assigned
/// there (by default or remapped), otherwise "macOS". None off the main thread (HIToolbox).
#[doc(hidden)] pub fn system_owner(shortcut: &Shortcut) -> Option<String> {
    if !NSThread::is_main_thread() { return None; }
    let chord = (keycode(shortcut.key_name())?, carbon_mods(shortcut));
    if !symbolic_hotkeys().iter().any(|&(entry, enabled)| enabled && entry == chord) { return None; }
    Some(named(chord, &remapped()).unwrap_or("macOS").into())
}

/// The known shortcut whose effective chord is this one: the user's remapping, else its default.
fn named(chord: (u32, u32), remapped: &[(&str, Option<(u32, u32)>)]) -> Option<&'static str> {
    SYSTEM.iter().find(|(id, code, mods, _)| {
        let remap = id.and_then(|id| remapped.iter().find(|(r, _)| *r == id));
        remap.map_or(Some((*code, *mods)), |(_, at)| *at) == Some(chord)
    }).map(|(.., name)| *name)
}

/// Carbon's effective symbolic hotkeys, defaults included, as `((key code, modifiers), enabled)`.
fn symbolic_hotkeys() -> Vec<((u32, u32), bool)> {
    let mut array: CFArrayRef = ptr::null();
    // SAFETY: Copy rule: a successful call returns a `+1` retained array, released by `CfRef`.
    let array = unsafe {
        if CopySymbolicHotKeys(&mut array) != 0 { return Vec::new(); }
        let Some(array) = CfRef::from_create_rule(array) else { return Vec::new() };
        array
    };
    // SAFETY: `CF*GetTypeID` are pure CoreFoundation type-ID queries.
    let (dict_ty, bool_ty, num_ty) =
        unsafe { (CFDictionaryGetTypeID(), CFBooleanGetTypeID(), CFNumberGetTypeID()) };
    let number = |d: &CFDictionary, key: &CfRef<CFString>| -> Option<i64> {
        // SAFETY: `d` is a HIToolbox dictionary keyed by `CFString`s; `key` is a live `CFString`.
        let raw = unsafe { d.get_raw(key.as_type_ref()) }?;
        // SAFETY: `raw` is borrowed from `d` and validated against `CFNumberGetTypeID()`.
        unsafe { cf_cast_ref::<CFNumber>(raw, num_ty) }?.to_i64()
    };
    // HIToolbox defines these keys as CFSTR literals, not exported symbols.
    let [code, mods, enabled] = [
        "kHISymbolicHotKeyCode",
        "kHISymbolicHotKeyModifiers",
        "kHISymbolicHotKeyEnabled",
    ]
    .map(CFString::from_str);
    (0..array.len())
        .filter_map(|i| {
            let elem = array.get_raw(i)?;
            // SAFETY: `elem` is borrowed from live `array` and validated against `CFDictionaryGetTypeID()`.
            let d = unsafe { cf_cast_ref::<CFDictionary>(elem, dict_ty) }?;
            // SAFETY: `d` is keyed by `CFString`s; `enabled` is a live `CFString`.
            let enabled_raw = unsafe { d.get_raw(enabled.as_type_ref()) }?;
            // SAFETY: `enabled_raw` is borrowed from `d` and validated against `CFBooleanGetTypeID()`.
            let is_enabled = unsafe { cf_cast_ref::<CFBoolean>(enabled_raw, bool_ty) }?.value();
            let code = u32::try_from(number(d, &code)?).ok().filter(|&c| c != 65535)?;
            let mods = number(d, &mods)? as u32 & MODS;
            Some(((code, mods), is_enabled))
        })
        .collect()
}

/// The user's remappings of the named ids: id and its chord now, None when unassigned or disabled.
fn remapped() -> Vec<(&'static str, Option<(u32, u32)>)> {
    let pref_key = CFString::from_str("AppleSymbolicHotKeys");
    let app_id = CFString::from_str("com.apple.symbolichotkeys");
    // SAFETY: Copy rule: `CFPreferencesCopyAppValue` returns a `+1` retained property list or null.
    let Some(all_ref) = (unsafe {
        let raw = CFPreferencesCopyAppValue(pref_key.as_ptr(), app_id.as_ptr());
        CfRef::<CFType>::from_create_rule(raw.cast::<CFType>())
    }) else {
        return Vec::new();
    };
    // SAFETY: `CF*GetTypeID` are pure CoreFoundation type-ID queries.
    let (dict_ty, arr_ty, bool_ty, num_ty) = unsafe {
        (
            CFDictionaryGetTypeID(),
            CFArrayGetTypeID(),
            CFBooleanGetTypeID(),
            CFNumberGetTypeID(),
        )
    };
    // SAFETY: `all_ref` stays alive for the rest of this function and is validated as `CFDictionary`.
    let Some(all) = (unsafe { cf_cast_ref::<CFDictionary>(all_ref.as_type_ref(), dict_ty) }) else {
        return Vec::new();
    };
    let [enabled_key, value_key, params_key] =
        ["enabled", "value", "parameters"].map(CFString::from_str);
    SYSTEM
        .iter()
        .filter_map(|(id, ..)| {
            let id = (*id)?;
            let id_key = CFString::from_str(id);
            // SAFETY: Property-list dictionaries are keyed by `CFString`s.
            let entry_raw = unsafe { all.get_raw(id_key.as_type_ref()) }?;
            // SAFETY: `entry_raw` is borrowed from `all` and validated as `CFDictionary`.
            let entry = unsafe { cf_cast_ref::<CFDictionary>(entry_raw, dict_ty) }?;
            // SAFETY: Property-list dictionary lookup with a live `CFString` key.
            let enabled = unsafe { entry.get_raw(enabled_key.as_type_ref()) }
                // SAFETY: Borrowed from `entry` and validated as `CFBoolean`.
                .and_then(|v| unsafe { cf_cast_ref::<CFBoolean>(v, bool_ty) })
                .map(CFBoolean::value);
            // SAFETY: Property-list dictionary lookup with a live `CFString` key.
            let parameters = unsafe { entry.get_raw(value_key.as_type_ref()) }
                // SAFETY: Borrowed from `entry` and validated as `CFDictionary`.
                .and_then(|v| unsafe { cf_cast_ref::<CFDictionary>(v, dict_ty) })
                // SAFETY: Property-list dictionary lookup with a live `CFString` key.
                .and_then(|value| unsafe { value.get_raw(params_key.as_type_ref()) })
                // SAFETY: Borrowed from `value` and validated as `CFArray`.
                .and_then(|p| unsafe { cf_cast_ref::<CFArray>(p, arr_ty) });
            let at = |i| {
                parameters?
                    .get_raw(i)
                    // SAFETY: `parameters` entries are borrowed and validated as `CFNumber`.
                    .and_then(|v| unsafe { cf_cast_ref::<CFNumber>(v, num_ty) })
                    .and_then(CFNumber::to_i64)
            };
            Some((id, remap(enabled, at(1), at(2))?))
        })
        .collect()
}

/// A remap entry's chord: None (unassigned) when disabled or its key code is 65535; no remap
/// (outer None) when an enabled entry carries no chord.
fn remap(enabled: Option<bool>, code: Option<i64>, flags: Option<i64>) -> Option<Option<(u32, u32)>> {
    if enabled == Some(false) { return Some(None); }
    let (code, flags) = (code?, flags?);
    Some((code != 65535).then(|| (code as u32, ns_event_mods(flags as u32))))
}

fn ns_event_mods(flags: u32) -> u32 {
    [(1 << 17, SHIFT_KEY), (1 << 18, CONTROL), (1 << 19, OPTION), (1 << 20, CMD)].into_iter()
        .filter(|(bit, _)| flags & bit != 0).fold(0, |mods, (_, carbon)| mods | carbon)
}

#[doc(hidden)] pub fn keycode(key: &str) -> Option<u32> {
    // Carbon virtual key codes (physical ANSI positions, matching winit KeyCode semantics).
    Some(match key {
        "a" => 0, "s" => 1, "d" => 2, "f" => 3, "h" => 4, "g" => 5, "z" => 6, "x" => 7, "c" => 8, "v" => 9,
        "b" => 11, "q" => 12, "w" => 13, "e" => 14, "r" => 15, "y" => 16, "t" => 17,
        "1" => 18, "2" => 19, "3" => 20, "4" => 21, "6" => 22, "5" => 23, "equal" => 24, "9" => 25,
        "7" => 26, "minus" => 27, "8" => 28, "0" => 29, "bracketright" => 30, "o" => 31, "u" => 32,
        "bracketleft" => 33, "i" => 34, "p" => 35, "enter" => 36, "l" => 37, "j" => 38, "quote" => 39,
        "k" => 40, "semicolon" => 41, "backslash" => 42, "comma" => 43, "slash" => 44, "n" => 45,
        "m" => 46, "period" => 47, "tab" => 48, "space" => 49, "backquote" => 50, "backspace" => 51, "escape" => 53,
        "f17" => 64, "f18" => 79, "f19" => 80, "f20" => 90, "f5" => 96, "f6" => 97, "f7" => 98, "f3" => 99,
        "f8" => 100, "f9" => 101, "f11" => 103, "f13" => 105, "f16" => 106, "f14" => 107, "f10" => 109,
        "f12" => 111, "f15" => 113, "insert" => 114, "home" => 115, "pageup" => 116, "delete" => 117,
        "f4" => 118, "end" => 119, "f2" => 120, "pagedown" => 121, "f1" => 122,
        "left" => 123, "right" => 124, "down" => 125, "up" => 126,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn preference_modifiers_map_to_carbon_and_drop_fn() {
        use super::*;
        assert_eq!(ns_event_mods(1_179_648), CMD | SHIFT_KEY);
        assert_eq!(ns_event_mods(8_650_752), CONTROL);
        assert_eq!(ns_event_mods(786_432), CONTROL | OPTION);
    }

    #[test]
    fn a_remapped_system_shortcut_is_named_at_its_new_chord_only() {
        use super::*;
        let moved = remap(Some(true), Some(40), Some(1_835_008)).unwrap();
        assert_eq!(moved, Some((40, CMD | OPTION | CONTROL)));
        assert_eq!(named((40, CMD | OPTION | CONTROL), &[("64", moved)]), Some("Spotlight"));
        assert_eq!(named((49, CMD), &[("64", moved)]), None);
        assert_eq!(named((49, CMD), &[]), Some("Spotlight"));
        assert_eq!(remap(Some(false), Some(49), Some(1_048_576)), Some(None));
        assert_eq!(remap(None, Some(65535), Some(0)), Some(None));
        assert_eq!(named((49, CMD), &[("64", None)]), None);
        assert_eq!(remap(Some(true), None, None), None);
    }

    #[test]
    fn registration_retries_shared_only_for_disabled_symbolic_hotkeys() {
        use super::*;
        let chord = (49, CMD);

        let mut calls = Vec::new();
        let mut symbolic_calls = 0;
        let got = register_with_fallback(
            chord,
            |options| { calls.push(options); (0, 101u32) },
            || { symbolic_calls += 1; vec![(chord, false)] },
        );
        assert_eq!(got, Ok(101));
        assert_eq!(calls, vec![EXCLUSIVE]);
        assert_eq!(symbolic_calls, 0);

        let mut calls = Vec::new();
        let mut symbolic_calls = 0;
        let got = register_with_fallback(
            chord,
            |options| {
                calls.push(options);
                if options == EXCLUSIVE { (EXISTS as i32, 0u32) } else { (0, 202) }
            },
            || { symbolic_calls += 1; vec![((49, CMD | OPTION), true), (chord, false)] },
        );
        assert_eq!(got, Ok(202));
        assert_eq!(calls, vec![EXCLUSIVE, SHARED]);
        assert_eq!(symbolic_calls, 1);

        let mut calls = Vec::new();
        let mut symbolic_calls = 0;
        let got = register_with_fallback(
            chord,
            |options| { calls.push(options); (EXISTS as i32, 0u32) },
            || { symbolic_calls += 1; vec![(chord, true)] },
        );
        assert_eq!(got, Err(ShortcutError::Conflict));
        assert_eq!(calls, vec![EXCLUSIVE]);
        assert_eq!(symbolic_calls, 1);

        for entries in [vec![(chord, false), (chord, true)], vec![(chord, true), (chord, false)]] {
            let mut calls = Vec::new();
            let mut symbolic_calls = 0;
            let got = register_with_fallback(
                chord,
                |options| { calls.push(options); (EXISTS as i32, 0u32) },
                || { symbolic_calls += 1; entries },
            );
            assert_eq!(got, Err(ShortcutError::Conflict));
            assert_eq!(calls, vec![EXCLUSIVE]);
            assert_eq!(symbolic_calls, 1);
        }

        let mut calls = Vec::new();
        let mut symbolic_calls = 0;
        let got = register_with_fallback(
            chord,
            |options| { calls.push(options); (EXISTS as i32, 0u32) },
            || { symbolic_calls += 1; vec![((49, CMD | OPTION), false)] },
        );
        assert_eq!(got, Err(ShortcutError::Conflict));
        assert_eq!(calls, vec![EXCLUSIVE]);
        assert_eq!(symbolic_calls, 1);

        let mut calls = Vec::new();
        let mut symbolic_calls = 0;
        let got = register_with_fallback(
            chord,
            |options| { calls.push(options); (-50, 0u32) },
            || { symbolic_calls += 1; vec![(chord, false)] },
        );
        assert_eq!(got, Err(ShortcutError::Backend("native status -50".into())));
        assert_eq!(calls, vec![EXCLUSIVE]);
        assert_eq!(symbolic_calls, 0);

        for (retry_status, expected) in [
            (EXISTS as i32, ShortcutError::Conflict),
            (-50, ShortcutError::Backend("native status -50".into())),
        ] {
            let mut calls = Vec::new();
            let mut symbolic_calls = 0;
            let got = register_with_fallback(
                chord,
                |options| {
                    calls.push(options);
                    if options == EXCLUSIVE { (EXISTS as i32, 0u32) } else { (retry_status, 0u32) }
                },
                || { symbolic_calls += 1; vec![(chord, false)] },
            );
            assert_eq!(got, Err(expected));
            assert_eq!(calls, vec![EXCLUSIVE, SHARED]);
            assert_eq!(symbolic_calls, 1);
        }
    }

    #[test]
    fn printscreen_is_rejected_with_invalid_accelerator() {
        use super::*;
        assert_eq!(keycode("printscreen"), None);
        for accel in ["printscreen", "print", "prtsc", "ctrl+printscreen", "alt+printscreen"] {
            let shortcut: Shortcut = accel.parse().unwrap();
            assert_eq!(carbon_keycode(&shortcut), Err(ShortcutError::InvalidAccelerator(shortcut.to_string())), "{accel}");
        }
    }
}
