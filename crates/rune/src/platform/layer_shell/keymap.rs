//! One-entry, per-thread cache of the last compiled XKB keymap for Wayland layer-shell
//! overlays. Reuses the reference-counted `xkb::Keymap` handle and its resolved modifier masks
//! across `wl_keyboard.keymap` events carrying the same seat payload, while each surface
//! still creates its own `xkb::State`.
//!
//! Thread-local (like `compose.rs`) because libxkbcommon's reference counts are not atomic.

use std::cell::RefCell;

use xkbcommon::xkb;

use crate::input::xkb_mods::{ResolvedModMasks, resolve_keymap_masks};
use crate::platform::layer_shell_machine::keymap_cache::KeymapCache;

/// A compiled XKB keymap handle paired with its resolved virtual-modifier bitmasks.
#[derive(Clone)]
pub(super) struct CompiledKeymap {
    pub(super) keymap: xkb::Keymap,
    pub(super) mod_masks: ResolvedModMasks,
}

struct ThreadCache {
    cache: KeymapCache<CompiledKeymap>,
    #[cfg(test)]
    compiles: usize,
}

impl ThreadCache {
    const fn new() -> Self {
        Self {
            cache: KeymapCache::new(),
            #[cfg(test)]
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
pub(super) fn compile_keymap(text: String) -> Option<CompiledKeymap> {
    CACHE.with(|cell| {
        let mut state = cell.borrow_mut();
        #[cfg(test)]
        let ThreadCache { cache, compiles } = &mut *state;
        #[cfg(not(test))]
        let ThreadCache { cache } = &mut *state;
        cache.get_or_compile(text, |map| {
            #[cfg(test)]
            {
                *compiles += 1;
            }
            let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
            let keymap = xkb::Keymap::new_from_string(
                &context,
                map,
                xkb::KEYMAP_FORMAT_TEXT_V1,
                xkb::COMPILE_NO_FLAGS,
            )?;
            let mod_masks = resolve_keymap_masks(&keymap);
            Some(CompiledKeymap { keymap, mod_masks })
        })
    })
}

#[cfg(test)]
pub(super) fn compilations_for_test() -> usize {
    CACHE.with(|cell| cell.borrow().compiles)
}

#[cfg(test)]
pub(super) fn clear_cache_for_test() {
    CACHE.with(|cell| {
        let mut state = cell.borrow_mut();
        state.cache.clear();
        state.compiles = 0;
    });
}
