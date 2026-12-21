//! One-entry, per-thread cache of the last compiled XKB keymap for Wayland layer-shell
//! overlays, plus XKB keymap/modifier/compose/keysym translation helpers.
//!
//! Reuses the reference-counted `xkb::Keymap` handle and its resolved modifier masks across
//! `wl_keyboard.keymap` events carrying the same seat payload, while each surface still creates
//! its own `xkb::State`. Thread-local (like `compose.rs`) because libxkbcommon's reference counts
//! are not atomic.

use std::cell::RefCell;
use std::os::fd::OwnedFd;

use super::xkb;

use crate::input::xkb_mods::{ResolvedModMasks, resolve_keymap_masks};
use crate::platform::layer_shell_machine::keyboard;
use crate::platform::layer_shell_machine::keymap_cache::KeymapCache;

/// A compiled XKB keymap handle paired with its resolved virtual-modifier bitmasks.
#[derive(Clone)]
#[doc(hidden)] pub struct CompiledKeymap {
    #[doc(hidden)] pub keymap: xkb::Keymap,
    #[doc(hidden)] pub mod_masks: ResolvedModMasks,
}

#[doc(hidden)] pub struct ThreadCache {
    cache: KeymapCache<CompiledKeymap>,
    #[cfg(any(test, feature = "test-hooks"))]
    compiles: usize,
}

impl ThreadCache {
    const fn new() -> Self {
        Self {
            cache: KeymapCache::new(),
            #[cfg(any(test, feature = "test-hooks"))]
            compiles: 0,
        }
    }
}

thread_local! {
    static CACHE: RefCell<ThreadCache> = const { RefCell::new(ThreadCache::new()) };
}

/// Returns a compiled XKB keymap and its resolved virtual-modifier masks for `text`,
/// reusing the calling thread's cached entry when the payload length and BLAKE3 digest match.
///
/// A payload that fails to compile returns `None` and leaves any existing cached entry intact.
#[doc(hidden)] pub fn compile_keymap(text: String) -> Option<CompiledKeymap> {
    compile_keymap_ref(&text)
}

/// Borrowed counterpart to [`compile_keymap`] for shared `Arc<str>` keymap payloads.
#[doc(hidden)] pub fn compile_keymap_ref(text: &str) -> Option<CompiledKeymap> {
    CACHE.with(|cell| {
        let mut state = cell.borrow_mut();
        #[cfg(any(test, feature = "test-hooks"))]
        let ThreadCache { cache, compiles } = &mut *state;
        #[cfg(not(any(test, feature = "test-hooks")))]
        let ThreadCache { cache } = &mut *state;
        cache.get_or_compile_ref(text, |map| {
            #[cfg(any(test, feature = "test-hooks"))]
            {
                *compiles += 1;
            }
            let context = xkb::Context::new()?;
            let keymap = xkb::Keymap::new_from_str(&context, map)?;
            let mod_masks = resolve_keymap_masks(&keymap);
            Some(CompiledKeymap { keymap, mod_masks })
        })
    })
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn compilations_for_test() -> usize {
    CACHE.with(|cell| cell.borrow().compiles)
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn clear_cache_for_test() {
    CACHE.with(|cell| {
        let mut state = cell.borrow_mut();
        state.cache.clear();
        state.compiles = 0;
    });
}

/// Reads a Wayland `wl_keyboard.keymap` fd from offset `0` without touching the open file
/// description's file offset. Compositors such as Hyprland and niri share one open file
/// description across clients and binds, so sequential `read()` advances the shared offset and
/// leaves later readers at EOF.
#[doc(hidden)] pub fn read_keymap_fd(fd: OwnedFd, size: u32) -> Option<String> {
    let file = std::fs::File::from(fd);
    keyboard::decode_keymap(size, |buf, offset| {
        winit::unix::xkb::read_keymap_fd_at(&file, buf, offset)
    })
}

#[doc(hidden)] pub fn key_mods(state: &xkb::State, masks: ResolvedModMasks) -> crate::Mods {
    let active = |name: &std::ffi::CStr| state.mod_name_is_active(name, xkb::STATE_MODS_EFFECTIVE);
    let eff = state.serialize_mods(xkb::STATE_MODS_EFFECTIVE);
    crate::input::key_table::mods_from_keys(
        active(xkb::MOD_NAME_SHIFT),
        active(xkb::MOD_NAME_CTRL),
        masks.alt_active(eff),
        masks.super_active(eff),
    )
}

#[doc(hidden)] pub fn key_modifier_state(
    state: &xkb::State,
    masks: ResolvedModMasks,
) -> crate::KeyModifierState {
    let eff = state.serialize_mods(xkb::STATE_MODS_EFFECTIVE);
    let caps_lock = state.mod_name_is_active(xkb::MOD_NAME_CAPS, xkb::STATE_MODS_EFFECTIVE);
    let num_lock = state.mod_name_is_active(xkb::MOD_NAME_NUM, xkb::STATE_MODS_EFFECTIVE);
    let scroll_led = state.keymap().led_get_index(xkb::LED_NAME_SCROLL);
    let scroll_lock = masks.scroll_lock_active(eff)
        || (scroll_led != xkb::LED_INVALID && state.led_index_is_active(scroll_led));
    let alt_graph = masks.alt_graph_active(eff);
    crate::KeyModifierState::default()
        .with_caps_lock(caps_lock)
        .with_num_lock(num_lock)
        .with_scroll_lock(scroll_lock)
        .with_alt_graph(alt_graph)
        .with_hyper(masks.hyper_active(eff))
        .with_xkb_meta(masks.meta_active(eff))
}

/// The text `code` (an XKB keycode, wire key + 8) types in its current layout with no
/// modifiers (its first shift level).
#[doc(hidden)] pub fn unmodified_text(state: &xkb::State, code: u32) -> Option<String> {
    let code = xkb::Keycode::new(code);
    let sym = *state
        .keymap()
        .key_get_syms_by_level(code, state.key_get_layout(code), 0)
        .first()?;
    Some(xkb::keysym_to_utf8(sym)).filter(|t| {
        !t.is_empty()
            && !if t.is_ascii() {
                t.as_bytes().iter().any(u8::is_ascii_control)
            } else {
                t.chars().any(char::is_control)
            }
    })
}

#[doc(hidden)] pub fn feed_compose(
    compose: &mut xkb::compose::State,
    sym: xkb::Keysym,
) -> keyboard::ComposeOutcome {
    use xkb::compose::{FeedResult, Status};
    match compose.feed(sym) {
        FeedResult::Ignored => keyboard::ComposeOutcome::Nothing,
        FeedResult::Accepted => match compose.status() {
            Status::Nothing => keyboard::ComposeOutcome::Nothing,
            Status::Composing => keyboard::ComposeOutcome::Composing,
            Status::Composed => {
                let text = compose.utf8();
                compose.reset();
                keyboard::ComposeOutcome::Composed(text)
            }
            Status::Cancelled => {
                compose.reset();
                keyboard::ComposeOutcome::Cancelled
            }
        },
    }
}

fn logical_modifier_for_sym(
    state: &xkb::State,
    code: xkb::Keycode,
    sym: xkb::Keysym,
) -> Option<crate::Modifier> {
    let base_sym = state
        .keymap()
        .key_get_syms_by_level(code, state.key_get_layout(code), 0)
        .first()
        .map(|s| s.raw());
    modifier_keysym(sym.raw(), base_sym)
}

/// Layout-level logical modifier override for an XKB keycode, sharing the level-0 fallback
/// used by [`key_event`].
#[doc(hidden)] pub fn logical_modifier_for_code(
    state: &xkb::State,
    code: u32,
) -> Option<crate::Modifier> {
    let code = xkb::Keycode::new(code);
    logical_modifier_for_sym(state, code, state.key_get_one_sym(code))
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn key_event(
    state: &xkb::State,
    masks: ResolvedModMasks,
    compose: Option<&mut xkb::compose::State>,
    escape_cancel: &mut crate::input::dead_key::State,
    code: u32,
    physical: Option<rune_el::shortcuts::PhysicalKeyCode>,
    pressed: bool,
    repeat: bool,
) -> (Option<String>, Option<crate::KeyEvent>, Option<crate::Modifier>) {
    let code = xkb::Keycode::new(code);
    let sym = state.key_get_one_sym(code);
    let mods = key_mods(state, masks);
    let named = named_keysym(sym.raw());
    let logical_modifier = logical_modifier_for_sym(state, code, sym);
    let is_escape = named == Some(crate::Key::Escape);
    let outcome = match (compose, keyboard::compose_action(pressed, repeat, mods)) {
        (Some(compose), keyboard::ComposeAction::Feed) => feed_compose(compose, sym),
        (Some(compose), keyboard::ComposeAction::ResetAndBypass) => {
            compose.reset();
            keyboard::ComposeOutcome::Nothing
        }
        (_, keyboard::ComposeAction::Bypass) | (None, _) => keyboard::ComposeOutcome::Nothing,
    };
    if matches!(outcome, keyboard::ComposeOutcome::Cancelled) && is_escape {
        escape_cancel.arm_swallow_escape();
        return (None, None, None);
    }
    if escape_cancel.step_escape_swallow(is_escape, pressed, repeat) {
        return (None, None, None);
    }
    let state_utf8 = state.key_get_utf8(code);
    let sym_utf8 = xkb::keysym_to_utf8(sym);
    let text = keyboard::physical_text(pressed, &outcome, &state_utf8, &sym_utf8);
    let logical = keyboard::key_event_with_compose(
        outcome,
        named,
        xkb::keysym_to_utf32(sym),
        state_utf8,
        mods,
        physical,
    );
    (text, logical, logical_modifier)
}

/// Layout-level logical modifier override for an XKB keysym (`ISO_Level3_*` -> `AltGraph`,
/// `Hyper_L/R` -> `HyperLeft/Right`, `Meta_L/R` -> `MetaLeft/Right` unless level 0 is `Alt_L/R`).
#[doc(hidden)] pub fn modifier_keysym(symbol: u32, base_symbol: Option<u32>) -> Option<crate::Modifier> {
    match symbol {
        0xfe03..=0xfe05 => Some(crate::Modifier::AltGraph),
        0xffed => Some(crate::Modifier::HyperLeft),
        0xffee => Some(crate::Modifier::HyperRight),
        0xffe7 => (!matches!(base_symbol, Some(0xffe9 | 0xffea))).then_some(crate::Modifier::MetaLeft),
        0xffe8 => (!matches!(base_symbol, Some(0xffe9 | 0xffea))).then_some(crate::Modifier::MetaRight),
        _ => None,
    }
}

/// The named key an XKB keysym is, or None for one that types (or nothing Rune names).
#[doc(hidden)] pub fn named_keysym(symbol: u32) -> Option<crate::Key> {
    Some(match symbol {
        0xff1b => crate::Key::Escape,
        0xff0d | 0xff8d => crate::Key::Enter,
        0xff08 => crate::Key::Backspace,
        0xffff | 0xff9f => crate::Key::Delete,
        0xff09 | 0xfe20 | 0xff89 => crate::Key::Tab,
        0xff50 | 0xff95 => crate::Key::Home,
        0xff57 | 0xff9c => crate::Key::End,
        0xff55 | 0xff9a => crate::Key::PageUp,
        0xff56 | 0xff9b => crate::Key::PageDown,
        0xff51 | 0xff96 => crate::Key::Left,
        0xff52 | 0xff97 => crate::Key::Up,
        0xff53 | 0xff98 => crate::Key::Right,
        0xff54 | 0xff99 => crate::Key::Down,
        0xffbe..=0xffd5 => crate::Key::Function((symbol - 0xffbe + 1) as u8),
        0xff91..=0xff94 => crate::Key::Function((symbol - 0xff91 + 1) as u8),
        0xff67 => crate::Key::ContextMenu,
        0xff63 | 0xff9e => crate::Key::Insert,
        0xff61 | 0xff15 => crate::Key::PrintScreen,
        0xffe5 => crate::Key::CapsLock,
        0xff7f => crate::Key::NumLock,
        0xff14 => crate::Key::ScrollLock,
        0xff7e => crate::Key::ModeChange,
        0xfe08 => crate::Key::GroupNext,
        0xff13 | 0xff6b => crate::Key::Pause,
        0x1008_ff14 => crate::Key::Media(crate::MediaKey::Play),
        0x1008_ff31 => crate::Key::Media(crate::MediaKey::Pause),
        0x1008_ff17 => crate::Key::Media(crate::MediaKey::Next),
        0x1008_ff16 => crate::Key::Media(crate::MediaKey::Previous),
        0x1008_ff15 => crate::Key::Media(crate::MediaKey::Stop),
        0x1008_ff97 => crate::Key::Media(crate::MediaKey::FastForward),
        0x1008_ff3e => crate::Key::Media(crate::MediaKey::Rewind),
        0x1008_ff26 => crate::Key::BrowserBack,
        0x1008_ff27 => crate::Key::BrowserForward,
        _ => return None,
    })
}
