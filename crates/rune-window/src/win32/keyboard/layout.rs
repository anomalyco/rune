//! Win32 keyboard layout translation cache (`ToUnicodeEx` 256-VK table) and modifier queries.

use std::cell::Cell;
use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::sync::{Arc, Mutex, OnceLock};

use rune_alloc::bitflags;
use rune_core::{FxBuildHasher, FxHashMap, FxHashSet};
use rune_win32::Win32::System::SystemServices::{LANG_JAPANESE, LANG_KOREAN};
use rune_win32::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardLayout, HKL, MAPVK_VK_TO_VSC_EX, MAPVK_VSC_TO_VK_EX, MapVirtualKeyExW,
    ToUnicodeEx, VIRTUAL_KEY, VK_ABNT_C2, VK_ACCEPT, VK_ADD, VK_APPS, VK_ATTN, VK_BACK,
    VK_BROWSER_BACK, VK_BROWSER_FAVORITES, VK_BROWSER_FORWARD, VK_BROWSER_HOME, VK_BROWSER_REFRESH,
    VK_BROWSER_SEARCH, VK_BROWSER_STOP, VK_CANCEL, VK_CAPITAL, VK_CLEAR, VK_CONTROL, VK_CONVERT,
    VK_CRSEL, VK_DECIMAL, VK_DELETE, VK_DIVIDE, VK_DOWN, VK_END, VK_EREOF, VK_ESCAPE, VK_EXECUTE,
    VK_EXSEL, VK_F1, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_F10, VK_F11,
    VK_F12, VK_F13, VK_F14, VK_F15, VK_F16, VK_F17, VK_F18, VK_F19, VK_F20, VK_F21, VK_F22,
    VK_F23, VK_F24, VK_FINAL, VK_HANGUL, VK_HANJA, VK_HELP, VK_HOME, VK_INSERT, VK_JUNJA, VK_KANA,
    VK_KANJI, VK_LAUNCH_APP1, VK_LAUNCH_APP2, VK_LAUNCH_MAIL, VK_LAUNCH_MEDIA_SELECT, VK_LBUTTON,
    VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MBUTTON, VK_MEDIA_NEXT_TRACK,
    VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP, VK_MENU, VK_MODECHANGE, VK_MULTIPLY,
    VK_NEXT, VK_NONCONVERT, VK_NUMLOCK, VK_NUMPAD0, VK_NUMPAD1, VK_NUMPAD2, VK_NUMPAD3, VK_NUMPAD4,
    VK_NUMPAD5, VK_NUMPAD6, VK_NUMPAD7, VK_NUMPAD8, VK_NUMPAD9, VK_OEM_ATTN, VK_OEM_AUTO,
    VK_OEM_BACKTAB, VK_OEM_CLEAR, VK_OEM_COPY, VK_OEM_ENLW, VK_OEM_FINISH, VK_PAUSE, VK_PLAY,
    VK_PRINT, VK_PRIOR, VK_PROCESSKEY, VK_RBUTTON, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU,
    VK_RSHIFT, VK_RWIN, VK_SCROLL, VK_SELECT, VK_SEPARATOR, VK_SHIFT, VK_SLEEP, VK_SNAPSHOT,
    VK_SPACE, VK_SUBTRACT, VK_TAB, VK_UP, VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
    VK_XBUTTON1, VK_XBUTTON2, VK_ZOOM,
};

use crate::keyboard::scancode::{from_win32_scancode, to_win32_scancode};
use crate::keyboard::{
    Key, KeyCode, KeyLocation, ModifiersState, NamedKey, NativeKey, PhysicalKey, SmolStr,
};

use crate::win32::{loword, primarylangid};

thread_local! {
    /// 1-slot thread-local front-cache of `(hkl, has_alt_graph)` so `LayoutCache::current_mods`
    /// avoids locking the global `layout_cache`, hashing `hkl`, and cloning/dropping `Arc<Layout>`
    /// on every `WM_MOUSEMOVE`. `LayoutCache::layouts` is keyed strictly by `hkl` and populated
    /// with `entry(...).or_insert(...)` (never overwritten or cleared), so matching `hkl` against
    /// `GetKeyboardLayout(0)` stays valid across layout switches; `prepare_layout` also clears
    /// this slot defensively.
    static LAST_ALT_GRAPH: Cell<Option<(u64, bool)>> = const { Cell::new(None) };
}

#[inline]
fn thread_locale_id(thread_id: u32) -> u64 {
    assert_layout_cache_unlocked();
    // SAFETY: `GetKeyboardLayout` accepts any thread id (or 0 for the calling thread).
    let hkl = unsafe { GetKeyboardLayout(thread_id) };
    hkl as usize as u64
}

#[cfg(test)]
pub(super) fn cached_alt_graph() -> Option<(u64, bool)> {
    LAST_ALT_GRAPH.try_with(Cell::get).ok().flatten()
}

/// Returns the process-global Win32 keyboard layout cache.
fn layout_cache() -> &'static Mutex<LayoutCache> {
    static CACHE: OnceLock<Mutex<LayoutCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(LayoutCache::default()))
}

#[cfg(not(test))]
#[inline]
fn lock_layout_cache() -> std::sync::MutexGuard<'static, LayoutCache> {
    layout_cache().lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(not(test))]
#[inline]
fn assert_layout_cache_unlocked() {}

#[cfg(test)]
mod lock_tracking {
    use std::cell::Cell;
    use std::ops::{Deref, DerefMut};
    use std::sync::MutexGuard;

    use super::{LayoutCache, layout_cache};

    thread_local! {
        static LAYOUT_CACHE_LOCK_HELD: Cell<bool> = const { Cell::new(false) };
    }

    pub(crate) struct LayoutCacheGuard {
        guard: MutexGuard<'static, LayoutCache>,
    }

    impl Deref for LayoutCacheGuard {
        type Target = LayoutCache;

        fn deref(&self) -> &Self::Target {
            &self.guard
        }
    }

    impl DerefMut for LayoutCacheGuard {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.guard
        }
    }

    impl Drop for LayoutCacheGuard {
        fn drop(&mut self) {
            LAYOUT_CACHE_LOCK_HELD.try_with(|held| held.set(false)).ok();
        }
    }

    /// Returns whether the calling thread currently holds [`layout_cache`].
    pub(crate) fn layout_cache_held_by_current_thread() -> bool {
        LAYOUT_CACHE_LOCK_HELD.try_with(Cell::get).unwrap_or(false)
    }

    /// Acquires [`layout_cache`] while recording current-thread ownership so parallel tests can
    /// verify the calling thread never holds the lock without racing sibling threads on `try_lock`.
    pub(crate) fn lock_layout_cache() -> LayoutCacheGuard {
        assert!(
            !layout_cache_held_by_current_thread(),
            "re-entrant lock of layout_cache on the same thread"
        );
        let guard = layout_cache().lock().unwrap_or_else(|e| e.into_inner());
        LAYOUT_CACHE_LOCK_HELD.try_with(|held| held.set(true)).ok();
        LayoutCacheGuard { guard }
    }

    #[inline]
    pub(super) fn assert_layout_cache_unlocked() {
        assert!(
            !layout_cache_held_by_current_thread(),
            "layout_cache must never be held across Win32 calls"
        );
    }
}

#[cfg(test)]
pub(crate) use self::lock_tracking::{
    layout_cache_held_by_current_thread, lock_layout_cache,
};
#[cfg(test)]
use self::lock_tracking::assert_layout_cache_unlocked;

/// Pre-warms the `ToUnicodeEx` 256-VK table for UI thread `thread_id` off the UI thread,
/// avoiding an 8–10 ms stall on the first key or mouse event.
pub(crate) fn warm_layout(thread_id: u32) {
    let hkl = thread_locale_id(thread_id);
    let cached = lock_layout_cache().layouts.contains_key(&hkl);
    if cached {
        return;
    }
    let layout = Arc::new(LayoutCache::prepare_layout(hkl));
    let mut cache = lock_layout_cache();
    cache.layouts.entry(hkl).or_insert(layout);
}

#[inline]
pub(crate) fn hkl_from_u64(locale_id: u64) -> HKL {
    std::ptr::without_provenance_mut::<c_void>(locale_id as usize)
}

fn key_pressed(vkey: VIRTUAL_KEY) -> bool {
    assert_layout_cache_unlocked();
    // SAFETY: `GetKeyState` queries the thread's synchronous key state table.
    unsafe { (GetKeyState(i32::from(vkey)) as u16 & 0x8000) != 0 }
}

fn key_toggled(vkey: VIRTUAL_KEY) -> bool {
    assert_layout_cache_unlocked();
    // SAFETY: `GetKeyState` queries the thread's synchronous toggle bit.
    unsafe { (GetKeyState(i32::from(vkey)) & 0x01) != 0 }
}

const NUMPAD_VKEYS: [VIRTUAL_KEY; 16] = [
    VK_NUMPAD0, VK_NUMPAD1, VK_NUMPAD2, VK_NUMPAD3, VK_NUMPAD4, VK_NUMPAD5, VK_NUMPAD6,
    VK_NUMPAD7, VK_NUMPAD8, VK_NUMPAD9, VK_MULTIPLY, VK_ADD, VK_SEPARATOR, VK_SUBTRACT,
    VK_DECIMAL, VK_DIVIDE,
];

fn numpad_keycodes() -> &'static FxHashSet<KeyCode> {
    static SET: OnceLock<FxHashSet<KeyCode>> = OnceLock::new();
    SET.get_or_init(|| {
        [
            KeyCode::Numpad0, KeyCode::Numpad1, KeyCode::Numpad2, KeyCode::Numpad3,
            KeyCode::Numpad4, KeyCode::Numpad5, KeyCode::Numpad6, KeyCode::Numpad7,
            KeyCode::Numpad8, KeyCode::Numpad9, KeyCode::NumpadMultiply, KeyCode::NumpadAdd,
            KeyCode::NumpadComma, KeyCode::NumpadSubtract, KeyCode::NumpadDecimal,
            KeyCode::NumpadDivide,
        ]
        .into_iter()
        .collect()
    })
}

bitflags! {
    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    pub(crate) struct WindowsModifiers: u8 {
        const SHIFT = 1 << 0;
        const CONTROL = 1 << 1;
        const ALT = 1 << 2;
        const CAPS_LOCK = 1 << 3;
        const FLAGS_END = 1 << 4;
    }
}

const _: () = {
    assert!(WindowsModifiers::FLAGS_END.bits() as usize == 16);
    assert!(
        (WindowsModifiers::SHIFT.bits()
            | WindowsModifiers::CONTROL.bits()
            | WindowsModifiers::ALT.bits()
            | WindowsModifiers::CAPS_LOCK.bits())
            == 0x0F
    );
};

impl WindowsModifiers {
    pub(crate) fn active_modifiers(key_state: &[u8; 256]) -> Self {
        let down = |vk: VIRTUAL_KEY| (key_state[usize::from(vk)] & 0x80) != 0;
        let mut result = Self::empty();
        if down(VK_SHIFT) || down(VK_LSHIFT) || down(VK_RSHIFT) {
            result.insert(Self::SHIFT);
        }
        if down(VK_CONTROL) || down(VK_LCONTROL) || down(VK_RCONTROL) {
            result.insert(Self::CONTROL);
        }
        if down(VK_MENU) || down(VK_LMENU) || down(VK_RMENU) {
            result.insert(Self::ALT);
        }
        if (key_state[usize::from(VK_CAPITAL)] & 0x01) != 0 {
            result.insert(Self::CAPS_LOCK);
        }
        result
    }

    pub(crate) fn apply_to_kbd_state(self, key_state: &mut [u8; 256]) {
        if self.intersects(Self::SHIFT) {
            key_state[usize::from(VK_SHIFT)] |= 0x80;
        } else {
            key_state[usize::from(VK_SHIFT)] &= !0x80;
            key_state[usize::from(VK_LSHIFT)] &= !0x80;
            key_state[usize::from(VK_RSHIFT)] &= !0x80;
        }
        if self.intersects(Self::CONTROL) {
            key_state[usize::from(VK_CONTROL)] |= 0x80;
        } else {
            key_state[usize::from(VK_CONTROL)] &= !0x80;
            key_state[usize::from(VK_LCONTROL)] &= !0x80;
            key_state[usize::from(VK_RCONTROL)] &= !0x80;
        }
        if self.intersects(Self::ALT) {
            key_state[usize::from(VK_MENU)] |= 0x80;
        } else {
            key_state[usize::from(VK_MENU)] &= !0x80;
            key_state[usize::from(VK_LMENU)] &= !0x80;
            key_state[usize::from(VK_RMENU)] &= !0x80;
        }
        if self.intersects(Self::CAPS_LOCK) {
            key_state[usize::from(VK_CAPITAL)] |= 0x01;
        } else {
            key_state[usize::from(VK_CAPITAL)] &= !0x01;
        }
    }

    /// Removes `CONTROL` unless `ALT` is also held (preserving Windows `AltGr == Ctrl+Alt`).
    pub(crate) fn remove_only_ctrl(mut self) -> Self {
        if !self.contains(Self::ALT) {
            self.remove(Self::CONTROL);
        }
        self
    }
}

pub(crate) struct Layout {
    pub(crate) hkl: u64,
    pub(crate) numlock_on_keys: FxHashMap<u16, Key>,
    pub(crate) numlock_off_keys: FxHashMap<u16, Key>,
    pub(crate) keys: [FxHashMap<KeyCode, Key>; 16],
    pub(crate) has_alt_graph: bool,
}

impl Layout {
    pub(crate) fn get_key(
        &self,
        mods: WindowsModifiers,
        num_lock_on: bool,
        vkey: VIRTUAL_KEY,
        physical_key: &PhysicalKey,
    ) -> Key {
        let native_code = NativeKey::Windows(vkey);
        if vkey == VK_MENU {
            return Key::Named(
                if self.has_alt_graph && matches!(physical_key, PhysicalKey::Code(KeyCode::AltRight))
                {
                    NamedKey::AltGraph
                } else {
                    NamedKey::Alt
                },
            );
        }
        let non_char =
            vkey_to_non_char_key(vkey, native_code.clone(), self.hkl, self.has_alt_graph);
        if !matches!(non_char, Key::Unidentified(_)) {
            return non_char;
        }
        if num_lock_on {
            if let Some(key) = self.numlock_on_keys.get(&vkey) {
                return key.clone();
            }
        } else if let Some(key) = self.numlock_off_keys.get(&vkey) {
            return key.clone();
        }
        if let PhysicalKey::Code(code) = physical_key {
            if let Some(keys) = self.keys.get(usize::from(mods.bits())) {
                if let Some(key) = keys.get(code) {
                    return key.clone();
                }
            }
        }
        Key::Unidentified(native_code)
    }
}

#[derive(Default)]
pub(crate) struct LayoutCache {
    pub(crate) layouts: FxHashMap<u64, Arc<Layout>>,
}

impl LayoutCache {
    fn layout_for(locale_id: u64) -> Arc<Layout> {
        let cached = lock_layout_cache().layouts.get(&locale_id).cloned();
        if let Some(layout) = cached {
            return layout;
        }
        let prepared = Arc::new(Self::prepare_layout(locale_id));
        let mut cache = lock_layout_cache();
        Arc::clone(cache.layouts.entry(locale_id).or_insert(prepared))
    }

    /// Returns the cached keyboard [`Layout`] for the calling thread without holding
    /// [`layout_cache`] across any Win32 call (`GetKeyboardLayout`, `MapVirtualKeyExW`,
    /// `ToUnicodeEx`).
    pub(crate) fn current_layout() -> Arc<Layout> {
        let locale_id = thread_locale_id(0);
        let layout = Self::layout_for(locale_id);
        LAST_ALT_GRAPH.try_with(|cell| cell.set(Some((locale_id, layout.has_alt_graph)))).ok();
        layout
    }

    /// Reads current modifier and lock states (`SHIFT`, `CONTROL`, `ALT`, `SUPER`, `CAPS_LOCK`,
    /// `NUM_LOCK`, `SCROLL_LOCK`, `ALT_GRAPH`) without holding `LAYOUT_CACHE` across Win32 calls.
    pub(crate) fn current_mods() -> ModifiersState {
        let locale_id = thread_locale_id(0);
        let has_alt_graph = match LAST_ALT_GRAPH.try_with(Cell::get).ok().flatten() {
            Some((cached_hkl, cached)) if cached_hkl == locale_id => cached,
            _ => {
                let has_alt_graph = Self::layout_for(locale_id).has_alt_graph;
                LAST_ALT_GRAPH.try_with(|cell| cell.set(Some((locale_id, has_alt_graph)))).ok();
                has_alt_graph
            }
        };
        let filter_out_altgr = has_alt_graph && key_pressed(VK_RMENU);
        let mut mods = ModifiersState::empty();
        mods.set(ModifiersState::SHIFT, key_pressed(VK_SHIFT));
        mods.set(ModifiersState::CONTROL, key_pressed(VK_CONTROL) && !filter_out_altgr);
        mods.set(ModifiersState::ALT, key_pressed(VK_MENU) && !filter_out_altgr);
        mods.set(ModifiersState::SUPER, key_pressed(VK_LWIN) || key_pressed(VK_RWIN));
        mods.set(ModifiersState::CAPS_LOCK, key_toggled(VK_CAPITAL));
        mods.set(ModifiersState::NUM_LOCK, key_toggled(VK_NUMLOCK));
        mods.set(ModifiersState::SCROLL_LOCK, key_toggled(VK_SCROLL));
        mods.set(ModifiersState::ALT_GRAPH, filter_out_altgr);
        mods
    }

    pub(crate) fn prepare_layout(locale_id: u64) -> Layout {
        assert_layout_cache_unlocked();
        LAST_ALT_GRAPH.try_with(|cell| cell.set(None)).ok();
        let hkl = hkl_from_u64(locale_id);
        let mods_end = WindowsModifiers::FLAGS_END.bits();
        let mut layout = Layout {
            hkl: locale_id,
            numlock_on_keys: FxHashMap::with_capacity_and_hasher(NUMPAD_VKEYS.len(), FxBuildHasher),
            numlock_off_keys: FxHashMap::with_capacity_and_hasher(
                numpad_keycodes().len(),
                FxBuildHasher,
            ),
            keys: [const { FxHashMap::with_hasher(FxBuildHasher) }; 16],
            has_alt_graph: false,
        };
        let mut key_state = [0u8; 256];
        let mut mapped = [(0u16, 0u32, KeyCode::Abort); 256];
        let mut mapped_len = 0usize;
        let mut distinct_keycodes = 0usize;

        for vk in 0..256u32 {
            // SAFETY: valid VK, map type, and HKL handle.
            let scancode = unsafe { MapVirtualKeyExW(vk, MAPVK_VK_TO_VSC_EX, hkl) };
            if scancode == 0 {
                continue;
            }
            let PhysicalKey::Code(keycode) = from_win32_scancode(scancode) else { continue };
            let vkey = vk as u16;
            if !mapped[..mapped_len].iter().any(|&(_, _, kc)| kc == keycode) {
                distinct_keycodes += 1;
            }
            mapped[mapped_len] = (vkey, scancode, keycode);
            mapped_len += 1;
            if !is_numpad_specific(vkey) && numpad_keycodes().contains(&keycode) {
                let map_vkey = keycode_to_vkey(keycode, locale_id);
                if map_vkey == 0 {
                    continue;
                }
                let val = vkey_to_non_char_key(vkey, NativeKey::Windows(vkey), locale_id, false);
                if !matches!(val, Key::Unidentified(_)) {
                    layout.numlock_off_keys.insert(map_vkey, val);
                }
            }
        }
        let mapped = &mapped[..mapped_len];

        for &vkey in &NUMPAD_VKEYS {
            let vk = u32::from(vkey);
            // SAFETY: valid VK, map type, and HKL handle.
            let scancode = unsafe { MapVirtualKeyExW(vk, MAPVK_VK_TO_VSC_EX, hkl) };
            if let ToUnicodeResult::Str(s) = Self::to_unicode_string(&key_state, vk, scancode, hkl) {
                layout.numlock_on_keys.insert(vkey, Key::Character(SmolStr::new(s)));
            }
        }

        for mod_bits in 0..mods_end {
            let mut keys_for_mod =
                FxHashMap::with_capacity_and_hasher(distinct_keycodes, FxBuildHasher);
            let mod_state = WindowsModifiers::from_bits_retain(mod_bits);
            mod_state.apply_to_kbd_state(&mut key_state);

            for &(vkey, scancode, key_code) in mapped {
                let vk = u32::from(vkey);
                let preliminary =
                    vkey_to_non_char_key(vkey, NativeKey::Windows(vkey), locale_id, false);
                if !matches!(preliminary, Key::Unidentified(_)) {
                    keys_for_mod.insert(key_code, preliminary);
                    continue;
                }
                let key = match Self::to_unicode_string(&key_state, vk, scancode, hkl) {
                    ToUnicodeResult::Str(s) => Key::Character(SmolStr::new(s)),
                    ToUnicodeResult::Dead(ch) => Key::Dead(ch),
                    ToUnicodeResult::None => {
                        if !mod_state.intersects(WindowsModifiers::ALT | WindowsModifiers::CONTROL)
                            && key_code == KeyCode::NumpadDivide
                        {
                            Key::Character(SmolStr::new("/"))
                        } else {
                            preliminary
                        }
                    }
                };
                if !layout.has_alt_graph
                    && mod_state == (WindowsModifiers::CONTROL | WindowsModifiers::ALT)
                {
                    let simple = &layout.keys[usize::from(WindowsModifiers::empty().bits())];
                    if let (Some(Key::Character(plain)), Key::Character(altgr)) =
                        (simple.get(&key_code), &key)
                    {
                        layout.has_alt_graph = altgr != plain;
                    }
                }
                keys_for_mod.insert(key_code, key);
            }
            layout.keys[usize::from(mod_bits)] = keys_for_mod;
        }

        if layout.has_alt_graph {
            for keys in &mut layout.keys {
                if let Some(key) = keys.get_mut(&KeyCode::AltRight) {
                    *key = Key::Named(NamedKey::AltGraph);
                }
            }
        }
        layout
    }

    pub(super) fn to_unicode_string(
        key_state: &[u8; 256],
        vkey: u32,
        scancode: u32,
        hkl: HKL,
    ) -> ToUnicodeResult {
        let mut buf = [0u16; 8];
        let preserve_state = preserves_dead_key_state();
        let flags = if preserve_state { 0x0000_0004 } else { 0 };
        // SAFETY: `key_state` is 256 bytes and `buf` is an 8-element writable UTF-16 slice.
        let mut len = unsafe {
            ToUnicodeEx(vkey, scancode, key_state.as_ptr(), buf.as_mut_ptr(), buf.len() as i32, flags, hkl)
        };
        if len < 0 {
            if preserve_state {
                return decode_dead_key(&buf, len);
            }
            // Consume the dead key by calling `ToUnicodeEx` again on builds lacking `0x4`.
            // SAFETY: same buffer and keyboard state.
            len = unsafe {
                ToUnicodeEx(vkey, scancode, key_state.as_ptr(), buf.as_mut_ptr(), buf.len() as i32, 0, hkl)
            };
            if len > 0 {
                let count = (len as usize).min(buf.len());
                if let Ok(s) = OsString::from_wide(&buf[..count]).into_string() {
                    if let Some(ch) = s.chars().next() {
                        return ToUnicodeResult::Dead(Some(ch));
                    }
                }
            }
            return ToUnicodeResult::Dead(None);
        }
        if len > 0 {
            let count = (len as usize).min(buf.len());
            if let Ok(s) = OsString::from_wide(&buf[..count]).into_string() {
                return ToUnicodeResult::Str(s);
            }
        }
        ToUnicodeResult::None
    }
}

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(super) enum ToUnicodeResult {
    Str(String),
    Dead(Option<char>),
    None,
}

pub(super) fn decode_dead_key(buf: &[u16], len: i32) -> ToUnicodeResult {
    let count = (len.unsigned_abs() as usize).min(buf.len());
    let ch = char::decode_utf16(buf[..count].iter().copied()).next().and_then(Result::ok);
    ToUnicodeResult::Dead(ch)
}

/// Returns whether `ToUnicodeEx` honors `wFlags` bit 2 (`0x4`) without mutating the calling
/// thread's kernel dead-key state.
///
/// Windows 10 Anniversary Update (build 14393) introduced `0x4`; Wine reports build 14393+ while
/// not reliably honoring bit 2, so fall back to the dead-key-clearing path under Wine.
#[inline]
pub(super) fn preserves_dead_key_state_for(build: Option<u32>, is_wine: bool) -> bool {
    build.is_some_and(|b| b >= 14393) && !is_wine
}

pub(super) fn preserves_dead_key_state() -> bool {
    preserves_dead_key_state_for(
        crate::win32::dark_mode::win10_build_version(),
        crate::win32::dll::is_wine(),
    )
}

fn is_numpad_specific(vk: VIRTUAL_KEY) -> bool {
    matches!(
        vk,
        VK_NUMPAD0 | VK_NUMPAD1 | VK_NUMPAD2 | VK_NUMPAD3 | VK_NUMPAD4 | VK_NUMPAD5
            | VK_NUMPAD6 | VK_NUMPAD7 | VK_NUMPAD8 | VK_NUMPAD9 | VK_ADD | VK_SUBTRACT
            | VK_DIVIDE | VK_DECIMAL | VK_SEPARATOR
    )
}

fn keycode_to_vkey(keycode: KeyCode, hkl: u64) -> VIRTUAL_KEY {
    let primary = u32::from(primarylangid(loword(hkl as u32)));
    let is_korean = primary == LANG_KOREAN;
    let is_japanese = primary == LANG_JAPANESE;
    match keycode {
        KeyCode::AltLeft => VK_LMENU,
        KeyCode::AltRight => VK_RMENU,
        KeyCode::Backspace | KeyCode::NumpadBackspace => VK_BACK,
        KeyCode::CapsLock => VK_CAPITAL,
        KeyCode::ContextMenu => VK_APPS,
        KeyCode::ControlLeft => VK_LCONTROL,
        KeyCode::ControlRight => VK_RCONTROL,
        KeyCode::Enter | KeyCode::NumpadEnter => VK_RETURN,
        KeyCode::SuperLeft => VK_LWIN,
        KeyCode::SuperRight => VK_RWIN,
        KeyCode::ShiftLeft => VK_LSHIFT,
        KeyCode::ShiftRight => VK_RSHIFT,
        KeyCode::Space => VK_SPACE,
        KeyCode::Tab => VK_TAB,
        KeyCode::Convert => VK_CONVERT,
        KeyCode::KanaMode => VK_KANA,
        KeyCode::Lang1 if is_korean => VK_HANGUL,
        KeyCode::Lang1 if is_japanese => VK_KANA,
        KeyCode::Lang2 if is_korean => VK_HANJA,
        KeyCode::Lang3 if is_japanese => VK_OEM_FINISH,
        KeyCode::NonConvert => VK_NONCONVERT,
        KeyCode::Delete => VK_DELETE,
        KeyCode::End => VK_END,
        KeyCode::Help => VK_HELP,
        KeyCode::Home => VK_HOME,
        KeyCode::Insert => VK_INSERT,
        KeyCode::PageDown => VK_NEXT,
        KeyCode::PageUp => VK_PRIOR,
        KeyCode::ArrowDown => VK_DOWN,
        KeyCode::ArrowLeft => VK_LEFT,
        KeyCode::ArrowRight => VK_RIGHT,
        KeyCode::ArrowUp => VK_UP,
        KeyCode::NumLock => VK_NUMLOCK,
        KeyCode::Numpad0 => VK_NUMPAD0,
        KeyCode::Numpad1 => VK_NUMPAD1,
        KeyCode::Numpad2 => VK_NUMPAD2,
        KeyCode::Numpad3 => VK_NUMPAD3,
        KeyCode::Numpad4 => VK_NUMPAD4,
        KeyCode::Numpad5 => VK_NUMPAD5,
        KeyCode::Numpad6 => VK_NUMPAD6,
        KeyCode::Numpad7 => VK_NUMPAD7,
        KeyCode::Numpad8 => VK_NUMPAD8,
        KeyCode::Numpad9 => VK_NUMPAD9,
        KeyCode::NumpadAdd => VK_ADD,
        KeyCode::NumpadClear => VK_CLEAR,
        KeyCode::NumpadComma => VK_SEPARATOR,
        KeyCode::NumpadDecimal => VK_DECIMAL,
        KeyCode::NumpadDivide => VK_DIVIDE,
        KeyCode::NumpadMultiply => VK_MULTIPLY,
        KeyCode::NumpadSubtract => VK_SUBTRACT,
        KeyCode::Escape => VK_ESCAPE,
        KeyCode::PrintScreen => VK_SNAPSHOT,
        KeyCode::ScrollLock => VK_SCROLL,
        KeyCode::Pause => VK_PAUSE,
        KeyCode::BrowserBack => VK_BROWSER_BACK,
        KeyCode::BrowserFavorites => VK_BROWSER_FAVORITES,
        KeyCode::BrowserForward => VK_BROWSER_FORWARD,
        KeyCode::BrowserHome => VK_BROWSER_HOME,
        KeyCode::BrowserRefresh => VK_BROWSER_REFRESH,
        KeyCode::BrowserSearch => VK_BROWSER_SEARCH,
        KeyCode::BrowserStop => VK_BROWSER_STOP,
        KeyCode::LaunchApp1 => VK_LAUNCH_APP1,
        KeyCode::LaunchApp2 => VK_LAUNCH_APP2,
        KeyCode::LaunchMail => VK_LAUNCH_MAIL,
        KeyCode::MediaPlayPause => VK_MEDIA_PLAY_PAUSE,
        KeyCode::MediaSelect => VK_LAUNCH_MEDIA_SELECT,
        KeyCode::MediaStop => VK_MEDIA_STOP,
        KeyCode::MediaTrackNext => VK_MEDIA_NEXT_TRACK,
        KeyCode::MediaTrackPrevious => VK_MEDIA_PREV_TRACK,
        KeyCode::AudioVolumeDown => VK_VOLUME_DOWN,
        KeyCode::AudioVolumeMute => VK_VOLUME_MUTE,
        KeyCode::AudioVolumeUp => VK_VOLUME_UP,
        KeyCode::Select => VK_SELECT,
        KeyCode::F1 => VK_F1,
        KeyCode::F2 => VK_F2,
        KeyCode::F3 => VK_F3,
        KeyCode::F4 => VK_F4,
        KeyCode::F5 => VK_F5,
        KeyCode::F6 => VK_F6,
        KeyCode::F7 => VK_F7,
        KeyCode::F8 => VK_F8,
        KeyCode::F9 => VK_F9,
        KeyCode::F10 => VK_F10,
        KeyCode::F11 => VK_F11,
        KeyCode::F12 => VK_F12,
        KeyCode::F13 => VK_F13,
        KeyCode::F14 => VK_F14,
        KeyCode::F15 => VK_F15,
        KeyCode::F16 => VK_F16,
        KeyCode::F17 => VK_F17,
        KeyCode::F18 => VK_F18,
        KeyCode::F19 => VK_F19,
        KeyCode::F20 => VK_F20,
        KeyCode::F21 => VK_F21,
        KeyCode::F22 => VK_F22,
        KeyCode::F23 => VK_F23,
        KeyCode::F24 => VK_F24,
        _ => 0,
    }
}

pub(super) fn vkey_to_non_char_key(
    vkey: VIRTUAL_KEY,
    native_code: NativeKey,
    hkl: u64,
    has_alt_graph: bool,
) -> Key {
    let primary = u32::from(primarylangid(loword(hkl as u32)));
    let is_korean = primary == LANG_KOREAN;
    let is_japanese = primary == LANG_JAPANESE;
    match vkey {
        VK_LBUTTON | VK_RBUTTON | VK_MBUTTON | VK_XBUTTON1 | VK_XBUTTON2 => {
            Key::Unidentified(NativeKey::Unidentified)
        }
        VK_CANCEL => Key::Unidentified(native_code),
        VK_BACK => Key::Named(NamedKey::Backspace),
        VK_TAB => Key::Named(NamedKey::Tab),
        VK_CLEAR | VK_OEM_CLEAR => Key::Named(NamedKey::Clear),
        VK_RETURN => Key::Named(NamedKey::Enter),
        VK_SHIFT | VK_LSHIFT | VK_RSHIFT => Key::Named(NamedKey::Shift),
        VK_CONTROL | VK_LCONTROL | VK_RCONTROL => Key::Named(NamedKey::Control),
        VK_MENU | VK_LMENU => Key::Named(NamedKey::Alt),
        VK_RMENU => Key::Named(if has_alt_graph { NamedKey::AltGraph } else { NamedKey::Alt }),
        VK_PAUSE => Key::Named(NamedKey::Pause),
        VK_CAPITAL => Key::Named(NamedKey::CapsLock),
        VK_HANGUL if is_korean => Key::Named(NamedKey::HangulMode),
        VK_KANA if is_japanese => Key::Named(NamedKey::KanaMode),
        VK_JUNJA => Key::Named(NamedKey::JunjaMode),
        VK_FINAL => Key::Named(NamedKey::FinalMode),
        VK_HANJA if is_korean => Key::Named(NamedKey::HanjaMode),
        VK_KANJI if is_japanese => Key::Named(NamedKey::KanjiMode),
        VK_ESCAPE => Key::Named(NamedKey::Escape),
        VK_CONVERT => Key::Named(NamedKey::Convert),
        VK_NONCONVERT => Key::Named(NamedKey::NonConvert),
        VK_ACCEPT => Key::Named(NamedKey::Accept),
        VK_MODECHANGE => Key::Named(NamedKey::ModeChange),
        VK_SPACE => Key::Named(NamedKey::Space),
        VK_PRIOR => Key::Named(NamedKey::PageUp),
        VK_NEXT => Key::Named(NamedKey::PageDown),
        VK_END => Key::Named(NamedKey::End),
        VK_HOME => Key::Named(NamedKey::Home),
        VK_LEFT => Key::Named(NamedKey::ArrowLeft),
        VK_UP => Key::Named(NamedKey::ArrowUp),
        VK_RIGHT => Key::Named(NamedKey::ArrowRight),
        VK_DOWN => Key::Named(NamedKey::ArrowDown),
        VK_SELECT => Key::Named(NamedKey::Select),
        VK_PRINT => Key::Named(NamedKey::Print),
        VK_EXECUTE => Key::Named(NamedKey::Execute),
        VK_SNAPSHOT => Key::Named(NamedKey::PrintScreen),
        VK_INSERT => Key::Named(NamedKey::Insert),
        VK_DELETE => Key::Named(NamedKey::Delete),
        VK_HELP => Key::Named(NamedKey::Help),
        VK_LWIN | VK_RWIN => Key::Named(NamedKey::Super),
        VK_APPS => Key::Named(NamedKey::ContextMenu),
        VK_SLEEP => Key::Named(NamedKey::Standby),
        VK_F1 => Key::Named(NamedKey::F1),
        VK_F2 => Key::Named(NamedKey::F2),
        VK_F3 => Key::Named(NamedKey::F3),
        VK_F4 => Key::Named(NamedKey::F4),
        VK_F5 => Key::Named(NamedKey::F5),
        VK_F6 => Key::Named(NamedKey::F6),
        VK_F7 => Key::Named(NamedKey::F7),
        VK_F8 => Key::Named(NamedKey::F8),
        VK_F9 => Key::Named(NamedKey::F9),
        VK_F10 => Key::Named(NamedKey::F10),
        VK_F11 => Key::Named(NamedKey::F11),
        VK_F12 => Key::Named(NamedKey::F12),
        VK_F13 => Key::Named(NamedKey::F13),
        VK_F14 => Key::Named(NamedKey::F14),
        VK_F15 => Key::Named(NamedKey::F15),
        VK_F16 => Key::Named(NamedKey::F16),
        VK_F17 => Key::Named(NamedKey::F17),
        VK_F18 => Key::Named(NamedKey::F18),
        VK_F19 => Key::Named(NamedKey::F19),
        VK_F20 => Key::Named(NamedKey::F20),
        VK_F21 => Key::Named(NamedKey::F21),
        VK_F22 => Key::Named(NamedKey::F22),
        VK_F23 => Key::Named(NamedKey::F23),
        VK_F24 => Key::Named(NamedKey::F24),
        VK_NUMLOCK => Key::Named(NamedKey::NumLock),
        VK_SCROLL => Key::Named(NamedKey::ScrollLock),
        VK_BROWSER_BACK => Key::Named(NamedKey::BrowserBack),
        VK_BROWSER_FORWARD => Key::Named(NamedKey::BrowserForward),
        VK_BROWSER_REFRESH => Key::Named(NamedKey::BrowserRefresh),
        VK_BROWSER_STOP => Key::Named(NamedKey::BrowserStop),
        VK_BROWSER_SEARCH => Key::Named(NamedKey::BrowserSearch),
        VK_BROWSER_FAVORITES => Key::Named(NamedKey::BrowserFavorites),
        VK_BROWSER_HOME => Key::Named(NamedKey::BrowserHome),
        VK_VOLUME_MUTE => Key::Named(NamedKey::AudioVolumeMute),
        VK_VOLUME_DOWN => Key::Named(NamedKey::AudioVolumeDown),
        VK_VOLUME_UP => Key::Named(NamedKey::AudioVolumeUp),
        VK_MEDIA_NEXT_TRACK => Key::Named(NamedKey::MediaTrackNext),
        VK_MEDIA_PREV_TRACK => Key::Named(NamedKey::MediaTrackPrevious),
        VK_MEDIA_STOP => Key::Named(NamedKey::MediaStop),
        VK_MEDIA_PLAY_PAUSE => Key::Named(NamedKey::MediaPlayPause),
        VK_LAUNCH_MAIL => Key::Named(NamedKey::LaunchMail),
        VK_LAUNCH_MEDIA_SELECT => Key::Named(NamedKey::LaunchMediaPlayer),
        VK_LAUNCH_APP1 => Key::Named(NamedKey::LaunchApplication1),
        VK_LAUNCH_APP2 => Key::Named(NamedKey::LaunchApplication2),
        VK_PROCESSKEY => Key::Named(NamedKey::Process),
        VK_OEM_ATTN => Key::Named(NamedKey::Attn),
        VK_OEM_FINISH if is_japanese => Key::Named(NamedKey::Katakana),
        VK_OEM_COPY => Key::Named(NamedKey::Copy),
        VK_OEM_AUTO => Key::Named(NamedKey::Hankaku),
        VK_OEM_ENLW => Key::Named(NamedKey::Zenkaku),
        VK_OEM_BACKTAB => Key::Named(NamedKey::Romaji),
        VK_ATTN => Key::Named(NamedKey::KanaMode),
        VK_CRSEL => Key::Named(NamedKey::CrSel),
        VK_EXSEL => Key::Named(NamedKey::ExSel),
        VK_EREOF => Key::Named(NamedKey::EraseEof),
        VK_PLAY => Key::Named(NamedKey::Play),
        VK_ZOOM => Key::Named(NamedKey::ZoomToggle),
        _ => Key::Unidentified(native_code),
    }
}

/// Standard Win32 hardware scancode fallback for sided modifier VKs when the active layout
/// omits a reverse `MAPVK_VK_TO_VSC_EX` mapping (such as Korean `kbd101a.dll`, where `0xE01D`
/// and `0xE038` map to `VK_HANJA`/`VK_HANGUL` so `VK_RCONTROL`/`VK_RMENU` map to `0`).
pub(crate) fn fallback_modifier_scancode(vkey: VIRTUAL_KEY) -> u16 {
    let code = match vkey {
        VK_LCONTROL => KeyCode::ControlLeft,
        VK_RCONTROL => KeyCode::ControlRight,
        VK_LSHIFT => KeyCode::ShiftLeft,
        VK_RSHIFT => KeyCode::ShiftRight,
        VK_LMENU => KeyCode::AltLeft,
        VK_RMENU => KeyCode::AltRight,
        VK_LWIN => KeyCode::SuperLeft,
        VK_RWIN => KeyCode::SuperRight,
        _ => return 0,
    };
    to_win32_scancode(PhysicalKey::Code(code)).unwrap_or(0) as u16
}

pub(super) fn resolve_vk_scancode(vkey: VIRTUAL_KEY, hkl: HKL) -> u16 {
    // SAFETY: valid VK, map type, and HKL handle.
    let scancode = unsafe { MapVirtualKeyExW(u32::from(vkey), MAPVK_VK_TO_VSC_EX, hkl) as u16 };
    if scancode != 0 { scancode } else { fallback_modifier_scancode(vkey) }
}

pub(super) fn get_location(vkey: VIRTUAL_KEY, scancode: u16, hkl: HKL) -> KeyLocation {
    // SAFETY: valid scancode, map type, and HKL handle.
    let mapped_vk = unsafe { MapVirtualKeyExW(u32::from(scancode), MAPVK_VSC_TO_VK_EX, hkl) } as u16;
    resolve_location(vkey, scancode, mapped_vk)
}

pub(super) fn resolve_location(
    vkey: VIRTUAL_KEY,
    scancode: u16,
    mapped_vk: VIRTUAL_KEY,
) -> KeyLocation {
    let extended = (scancode & 0xe000) == 0xe000;
    match vkey {
        VK_LSHIFT | VK_LCONTROL | VK_LMENU | VK_LWIN => return KeyLocation::Left,
        VK_RSHIFT | VK_RCONTROL | VK_RMENU | VK_RWIN => return KeyLocation::Right,
        VK_CONTROL | VK_MENU => {
            return match mapped_vk {
                VK_LCONTROL | VK_LMENU => KeyLocation::Left,
                VK_RCONTROL | VK_RMENU => KeyLocation::Right,
                _ if extended => KeyLocation::Right,
                _ => KeyLocation::Left,
            };
        }
        VK_SHIFT => {
            return match mapped_vk {
                VK_LSHIFT => KeyLocation::Left,
                VK_RSHIFT => KeyLocation::Right,
                _ if scancode == fallback_modifier_scancode(VK_RSHIFT) => KeyLocation::Right,
                _ => KeyLocation::Left,
            };
        }
        _ => {}
    }
    match mapped_vk {
        VK_RETURN if extended => KeyLocation::Numpad,
        VK_INSERT | VK_DELETE | VK_END | VK_DOWN | VK_NEXT | VK_LEFT | VK_CLEAR | VK_RIGHT
        | VK_HOME | VK_UP | VK_PRIOR => {
            if extended { KeyLocation::Standard } else { KeyLocation::Numpad }
        }
        VK_NUMPAD0 | VK_NUMPAD1 | VK_NUMPAD2 | VK_NUMPAD3 | VK_NUMPAD4 | VK_NUMPAD5
        | VK_NUMPAD6 | VK_NUMPAD7 | VK_NUMPAD8 | VK_NUMPAD9 | VK_DECIMAL | VK_DIVIDE
        | VK_MULTIPLY | VK_SUBTRACT | VK_ADD | VK_ABNT_C2 => KeyLocation::Numpad,
        _ => KeyLocation::Standard,
    }
}
