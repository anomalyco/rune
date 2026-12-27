//! Thread-local snapshot of unshifted printable key labels for the active XKB keymap and layout.
//!
//! `XkbKeymap` and `XkbState` are `!Send + !Sync` (libxkbcommon refcounts are non-atomic), and
//! retaining a snapshot of resolved UTF-8 labels avoids holding any `libxkbcommon` handle in TLS
//! while keeping lookups O(1) and isolated per thread (matching the UI-thread contract on macOS
//! and Windows).

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering};

use rune_xkb::{self as xkb, xkb_state_component};

use crate::keyboard::{KeyCode, PhysicalKey, scancode};

use super::{Keycode, Keysym, XkbKeymap, XkbState, keysym_to_utf8};

/// Matches `keyboard::scancode::EVDEV_LUT_LEN` (covers every mapped `KeyCode` evdev scancode).
const EVDEV_CAP: usize = 196;

static NEXT_KEYMAP_ID: AtomicU64 = AtomicU64::new(1);

rune_core::tls::thread_local! {
    static ACTIVE_LAYOUT: RefCell<Option<LayoutSnapshot>> = const { RefCell::new(None) };
    static LAYOUT_GENERATION: Cell<u64> = const { Cell::new(0) };
}

struct LayoutSnapshot {
    keymap_id: u64,
    layout: u32,
    name: Option<String>,
    text: String,
    spans: [(u16, u8); EVDEV_CAP],
}

impl LayoutSnapshot {
    fn build(keymap_id: u64, layout: u32, keymap: &XkbKeymap, state: &XkbState) -> Self {
        let mut text = String::with_capacity(96);
        let mut spans = [(0u16, 0u8); EVDEV_CAP];
        for evdev in 1..EVDEV_CAP as u32 {
            let keycode = Keycode::new(evdev + 8);
            let key_layout = state.key_get_layout(keycode);
            if key_layout == xkb::XKB_LAYOUT_INVALID {
                continue;
            }
            let keysym = keymap.first_keysym_by_level(key_layout, keycode.raw());
            if keysym == 0 {
                continue;
            }
            let Some(label) = keysym_display_label(keysym) else {
                continue;
            };
            let Ok(start) = u16::try_from(text.len()) else {
                break;
            };
            let Ok(len) = u8::try_from(label.len()) else {
                continue;
            };
            text.push_str(&label);
            spans[evdev as usize] = (start, len);
        }
        let name = keymap.layout_name(layout);
        Self { keymap_id, layout, name, text, spans }
    }
}

pub(crate) fn next_keymap_id() -> u64 {
    NEXT_KEYMAP_ID.fetch_add(1, Ordering::Relaxed)
}

/// Publishes the active unshifted key labels for `(keymap, state)` on the current thread.
///
/// Returns `true` and increments [`active_layout_generation`] only when the resolved label table
/// actually changed (including the transition from no loaded keymap to the first keymap).
pub(crate) fn publish_active_layout(
    keymap_id: u64,
    keymap: &XkbKeymap,
    state: &XkbState,
) -> bool {
    let layout = state.serialize_layout(xkb_state_component::XKB_STATE_LAYOUT_EFFECTIVE);
    let unchanged_key = ACTIVE_LAYOUT.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|cur| cur.keymap_id == keymap_id && cur.layout == layout)
    });
    if unchanged_key {
        return false;
    }
    let next = LayoutSnapshot::build(keymap_id, layout, keymap, state);
    let changed = ACTIVE_LAYOUT.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let labels_changed = borrow.as_ref().is_none_or(|cur| {
            cur.text != next.text || cur.spans != next.spans || cur.name != next.name
        });
        *borrow = Some(next);
        labels_changed
    });
    if changed {
        LAYOUT_GENERATION.with(|g| g.set(g.get().wrapping_add(1)));
    }
    changed
}

/// Returns the unshifted printable label for `key` from the active XKB keymap and layout on the
/// current thread, or `None` when no keymap is loaded or the key produces no printable symbol.
pub fn active_key_label(key: KeyCode) -> Option<String> {
    let evdev = usize::try_from(scancode::to_evdev_scancode(PhysicalKey::Code(key))?).ok()?;
    ACTIVE_LAYOUT.with(|slot| {
        let borrow = slot.borrow();
        let snap = borrow.as_ref()?;
        let &(start, len) = snap.spans.get(evdev)?;
        if len == 0 {
            return None;
        }
        let start = usize::from(start);
        snap.text.get(start..start + usize::from(len)).map(str::to_owned)
    })
}

/// Returns the active XKB layout (group) name on the current thread (for example
/// `"English (US)"`), or `None` when no keymap is loaded or the layout is unnamed.
pub fn active_layout_name() -> Option<String> {
    ACTIVE_LAYOUT.with(|slot| slot.borrow().as_ref().and_then(|snap| snap.name.clone()))
}

/// Monotonic counter incremented on the current thread whenever the published XKB keycap label
/// table changes (keymap load/reload with different labels, effective layout group switch, or
/// clear).
#[inline]
pub fn active_layout_generation() -> u64 {
    LAYOUT_GENERATION.with(Cell::get)
}

/// Publishes `(keymap, state)` as the current thread's active XKB layout snapshot.
#[doc(hidden)]
pub fn publish_keymap_layout(keymap: &XkbKeymap, state: &XkbState) -> bool {
    publish_active_layout(next_keymap_id(), keymap, state)
}

/// Clears the current thread's active XKB layout snapshot.
#[doc(hidden)]
pub fn clear_active_layout() {
    let had = ACTIVE_LAYOUT.with(|slot| slot.borrow_mut().take().is_some());
    if had {
        LAYOUT_GENERATION.with(|g| g.set(g.get().wrapping_add(1)));
    }
}

fn keysym_display_label(keysym: u32) -> Option<String> {
    if let Some(dead) = dead_keysym_label(keysym) {
        return Some(dead.to_owned());
    }
    let label = keysym_to_utf8(Keysym::new(keysym));
    if label.is_empty() || label.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    Some(label)
}

/// Maps standard X11/XKB dead-key keysyms (`XKB_KEY_dead_*`, `0xfe50..=0xfe5c`) to their printed
/// spacing diacritic because `xkb_keysym_to_utf8` returns empty for dead keys (matching macOS
/// `kUCKeyTranslateNoDeadKeysMask`).
fn dead_keysym_label(keysym: u32) -> Option<&'static str> {
    Some(match keysym {
        0xfe50 => "`", // dead_grave
        0xfe51 => "´", // dead_acute
        0xfe52 => "^", // dead_circumflex
        0xfe53 => "~", // dead_tilde
        0xfe54 => "¯", // dead_macron
        0xfe55 => "˘", // dead_breve
        0xfe56 => "˙", // dead_abovedot
        0xfe57 => "¨", // dead_diaeresis
        0xfe58 => "˚", // dead_abovering
        0xfe59 => "˝", // dead_doubleacute
        0xfe5a => "ˇ", // dead_caron
        0xfe5b => "¸", // dead_cedilla
        0xfe5c => "˛", // dead_ogonek
        _ => return None,
    })
}
