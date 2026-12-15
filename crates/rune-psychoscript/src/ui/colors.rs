//! Generation-stamped O(1) colour lookup cache reused across renders on a VM.

use rune::Color;
use rune_core::fx::FxHashMap;

/// Upper bound on cached colour entries per VM so dynamic `#rrggbb` strings stay bounded.
pub(crate) const COLOR_CACHE_CAP: usize = 512;
/// Maximum byte length of a colour token/hex string retained in [`ColorCache`].
pub(crate) const MAX_COLOR_KEY_BYTES: usize = 128;

/// Generation-stamped O(1) colour lookup cache reused across renders on a VM so active token
/// `Box<str>` keys are reused in place while preserving dynamic [`super::Palette`] semantics.
#[derive(Default)]
pub(crate) struct ColorCache {
    entries: FxHashMap<Box<str>, (u64, Color)>,
    last_render: u64,
    pruned_render: u64,
}

impl ColorCache {
    #[inline]
    pub(crate) fn get(&self, name: &str, render: u64) -> Option<Color> {
        if name.len() > MAX_COLOR_KEY_BYTES {
            return None;
        }
        self.entries
            .get(name)
            .and_then(|&(r, c)| (r == render).then_some(c))
    }

    pub(crate) fn insert(&mut self, name: &str, render: u64, color: Color) {
        self.last_render = render;
        if name.len() > MAX_COLOR_KEY_BYTES {
            return;
        }
        if let Some(slot) = self.entries.get_mut(name) {
            *slot = (render, color);
            return;
        }
        if self.entries.len() >= COLOR_CACHE_CAP {
            if self.pruned_render != render {
                self.pruned_render = render;
                self.entries.retain(|_, (r, _)| *r == render);
            }
            if self.entries.len() >= COLOR_CACHE_CAP {
                return;
            }
        }
        self.entries.insert(Box::from(name), (render, color));
    }

    /// Drops one-off entries unused on the most recent render and shrinks with 2× hysteresis
    /// (and to 0 when empty).
    pub(crate) fn trim(&mut self) {
        let keep = self.last_render;
        self.entries.retain(|_, (r, _)| *r == keep);
        if self.entries.is_empty() {
            if self.entries.capacity() > 0 {
                self.entries.shrink_to_fit();
            }
            return;
        }
        let cap = self.entries.len().saturating_mul(2).max(16);
        if self.entries.capacity() > cap {
            self.entries.shrink_to(cap);
        }
    }

    /// Approximate Rust-heap bytes retained by cached colour entries and their hash table.
    pub(crate) fn retained_bytes(&self) -> usize {
        let table = self
            .entries
            .capacity()
            .saturating_mul(std::mem::size_of::<(Box<str>, (u64, Color))>() + 1);
        let keys: usize = self.entries.keys().map(|k| k.len()).sum();
        table.saturating_add(keys)
    }

    #[cfg(test)]
    #[cfg(feature = "compiler")]
    pub(crate) fn key_addr(&self, name: &str) -> Option<usize> {
        self.entries
            .get_key_value(name)
            .map(|(k, _)| k.as_ptr().addr())
    }

    #[cfg(test)]
    #[cfg(feature = "compiler")]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}
