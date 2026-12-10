//! Keybind (`@opencode/ui` data-display/keybind): small keycaps. A single character is
//! upper-cased ("k" draws K) unless [`Keybind::keep_case`] is set; names such as
//! `Shortcut::keycaps`'s "Space" draw as given.

use std::borrow::Cow;

use rune::{El, row, text};

use crate::Kit;

const KEYCAP_GAP: f32 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum KeybindVariant {
    #[default]
    Neutral,
    Ghost,
}

pub struct Keybind {
    keys: Vec<String>,
    variant: KeybindVariant,
    keep_case: bool,
}

impl Keybind {
    pub fn new<S: AsRef<str>>(keys: &[S]) -> Keybind {
        Keybind {
            keys: keys.iter().map(|k| k.as_ref().to_owned()).collect(),
            variant: KeybindVariant::Neutral,
            keep_case: false,
        }
    }
    pub fn variant(mut self, v: KeybindVariant) -> Self {
        self.variant = v;
        self
    }
    /// Keeps each keycap's authored case instead of upper-casing single characters.
    ///
    /// By default, a single character such as `"g"` draws as `"G"`. Call `keep_case` when
    /// letter case distinguishes bindings (for example Vim-style `g` vs `G`).
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::{Keybind, Kit};
    ///
    /// let k = Kit::neutral(true);
    /// let lower = Keybind::new(&["g"]).keep_case().build(&k);
    /// let upper = Keybind::new(&["Shift", "G"]).keep_case().build(&k);
    /// # let _ = (lower, upper);
    /// ```
    pub fn keep_case(mut self) -> Self {
        self.keep_case = true;
        self
    }

    /// Pre-layout `[width, height]` in logical points under `k` (honouring
    /// [`Kit::with_text_scale`], custom [`crate::KeybindMetrics`], and [`Self::keep_case`]).
    ///
    /// Returns `[0.0, 0.0]` when no keys were provided. Borders are inset and take no layout space.
    pub fn size(&self, k: &Kit) -> [f32; 2] {
        if self.keys.is_empty() {
            return [0.0, 0.0];
        }
        let m = k.keybind_metrics();
        let mut width = 0.0f32;
        for (i, key) in self.keys.iter().enumerate() {
            if i > 0 {
                width += KEYCAP_GAP;
            }
            let cap = if self.keep_case { Cow::Borrowed(key.as_str()) } else { keycap_str(key) };
            let w = rune::text::measure(&cap, &[], m.label, None).0;
            let text_w = if w.is_finite() { w.max(0.0) } else { 0.0 };
            width += (text_w + m.padding_x * 2.0).max(m.height);
        }
        [width, m.height]
    }

    /// Pre-layout width in logical points under `k` (equivalent to `self.size(k)[0]`).
    pub fn measure_width(&self, k: &Kit) -> f32 {
        self.size(k)[0]
    }

    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let (fill, ink) = match self.variant {
            KeybindVariant::Neutral => (c.layer_03, c.text_muted),
            KeybindVariant::Ghost => (rune::Color::TRANSPARENT, c.text_faint),
        };
        let m = k.keybind_metrics();
        let (height, radius, padding_x) = (m.height, m.radius, m.padding_x);
        let border = match self.variant {
            KeybindVariant::Neutral if m.border_width > 0.0 && m.border_color.a > 0.0 => {
                Some((m.border_width, m.border_color))
            }
            _ => None,
        };
        let font = m.label;
        let label = self.keys.join(" ");
        let keep_case = self.keep_case;
        row().role("group").label(label).dir(rune::Direction::Ltr).gap(KEYCAP_GAP).center_y().children(self.keys.into_iter().enumerate().map(
            |(i, key)| {
                let cap = if keep_case { key } else { keycap(key) };
                let mut cap_el = row()
                    .key(format!("key{i}"))
                    .min_w(height)
                    .h(height)
                    .px(padding_x)
                    .center()
                    .radius(radius)
                    .fill(fill);
                if let Some((w, color)) = border {
                    cap_el = cap_el.border(w, color);
                }
                cap_el.child(text(cap).font(font).color(ink)).a11y_hidden()
            },
        ))
    }
}

fn keycap_str(key: &str) -> Cow<'_, str> {
    if key.chars().count() != 1 {
        return Cow::Borrowed(key);
    }
    let upper = key.to_uppercase();
    // Only when it maps back: Turkish "ı" would draw as "I", another key.
    if upper != key && upper.to_lowercase() == key {
        Cow::Owned(upper)
    } else {
        Cow::Borrowed(key)
    }
}

fn keycap(key: String) -> String {
    match keycap_str(&key) {
        Cow::Borrowed(_) => key,
        Cow::Owned(upper) => upper,
    }
}

#[cfg(test)]
#[path = "keybind_tests.rs"]
mod tests;
