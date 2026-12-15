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

    /// Returns the space-separated accessible label for this keybind's keycaps (matching the
    /// `aria-label` emitted by [`Self::build`]).
    pub fn aria_label(&self) -> String {
        self.keys.join(" ")
    }

    /// Returns this keybind formatted as a single WAI-ARIA `aria-keyshortcuts` chord
    /// (`"+"`-joined, escaping a literal `"+"` keycap as `"Plus"`).
    pub fn aria_keyshortcuts(&self) -> String {
        self.keys
            .iter()
            .map(|k| if k == "+" { "Plus" } else { k.as_str() })
            .collect::<Vec<_>>()
            .join("+")
    }

    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let m = k.keybind_metrics();
        let (fill, ink) = match self.variant {
            KeybindVariant::Neutral => (m.fill.unwrap_or(c.layer_03), m.text_color.unwrap_or(c.text_muted)),
            KeybindVariant::Ghost => (rune::Color::TRANSPARENT, c.text_faint),
        };
        let (height, radius, padding_x) = (m.height, m.radius, m.padding_x);
        let border = match self.variant {
            KeybindVariant::Neutral if m.border_width > 0.0 && m.border_color.a > 0.0 => {
                Some((m.border_width, m.border_color))
            }
            _ => None,
        };
        let font = m.label;
        let label = self.aria_label();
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

const UPPER_ASCII: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";

fn keycap_str(key: &str) -> Cow<'_, str> {
    if key.len() == 1 {
        let b = key.as_bytes()[0];
        return if b.is_ascii_lowercase() {
            let idx = usize::from(b - b'a');
            Cow::Borrowed(&UPPER_ASCII[idx..idx + 1])
        } else {
            Cow::Borrowed(key)
        };
    }
    let mut chars = key.chars();
    let Some(ch) = chars.next() else {
        return Cow::Borrowed(key);
    };
    if chars.next().is_some() {
        return Cow::Borrowed(key);
    }
    // Only when it maps back: Turkish "ı" would draw as "I", another key.
    let mut up = ch.to_uppercase();
    let (Some(u), None) = (up.next(), up.next()) else {
        return Cow::Borrowed(key);
    };
    if u == ch {
        return Cow::Borrowed(key);
    }
    let mut lo = u.to_lowercase();
    if lo.next() == Some(ch) && lo.next().is_none() {
        let mut out = String::with_capacity(u.len_utf8());
        out.push(u);
        Cow::Owned(out)
    } else {
        Cow::Borrowed(key)
    }
}

fn keycap(mut key: String) -> String {
    if key.len() == 1 {
        key.make_ascii_uppercase();
        return key;
    }
    match keycap_str(&key) {
        Cow::Borrowed(_) => key,
        Cow::Owned(upper) => upper,
    }
}

#[cfg(test)]
#[path = "keybind_tests.rs"]
mod tests;
