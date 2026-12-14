//! `--keys` and `--pointer`: screencast-style keycaps and click ripples drawn over headless
//! frames. A separate runtime draws them, so they never enter the app's tree.
//!
//! That runtime is a second instance of `Runtime` (about 1.46 MB of code in an app's release exe),
//! so a release build has the overlay only with Rune's `keys-overlay` feature; debug builds always
//! do. Without it `--keys` and `--pointer` stop the run with a message naming the feature.
#![cfg_attr(not(any(debug_assertions, feature = "keys-overlay")), allow(dead_code, unused_imports))]

use super::key_table;
use crate::edit::{Key, KeyEvent, Mods};
use crate::el::{El, col, el, text};
use crate::runtime::{Cx, Env, Runtime};
use crate::{Color, Transition, oklcha};

/// Typing within this many seconds of the last key joins its cap.
const BURST: f64 = 1.0;
/// A cap stays this long after its last key, then fades out.
const HOLD: f64 = 1.5;
/// Caps on screen at once; older ones leave early.
const SHOWN: usize = 3;
/// Typed characters a cap shows before eliding the oldest.
const TYPED: usize = 24;
/// A ripple holds this long before it expands and fades.
const RIPPLE: f64 = 0.12;
const MARGIN: f32 = 24.0;

/// Where the caps sit.
#[cfg_attr(all(target_arch = "wasm32", not(feature = "tooling")), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Corner {
    #[default]
    BottomLeft,
    Bottom,
    BottomRight,
    TopLeft,
    Top,
    TopRight,
}

#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
impl Corner {
    pub(crate) fn parse(s: &str) -> Option<Corner> {
        Some(match s {
            "bottom-left" => Corner::BottomLeft,
            "bottom" => Corner::Bottom,
            "bottom-right" => Corner::BottomRight,
            "top-left" => Corner::TopLeft,
            "top" => Corner::Top,
            "top-right" => Corner::TopRight,
            _ => return None,
        })
    }
}

/// One keycap: a burst of typing, or a chord with its repeat count.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Cap {
    pub id: u64,
    text: String,
    typing: bool,
    count: u32,
    last: f64,
}

impl Cap {
    pub(crate) fn label(&self) -> String {
        if self.typing {
            if self.text.trim().is_empty() {
                let n = if self.text.is_ascii() {
                    self.text.len().min(TYPED)
                } else {
                    self.text.chars().take(TYPED).count()
                };
                return "␣".repeat(n);
            }
            let tail = if self.text.is_ascii() {
                (self.text.len() > TYPED).then(|| &self.text[self.text.len() - (TYPED - 1)..])
            } else {
                let mut rev = self.text.char_indices().rev();
                if let Some((start, _)) = rev.nth(TYPED - 2) && rev.nth(1).is_some() {
                    Some(&self.text[start..])
                } else {
                    None
                }
            };
            let Some(tail) = tail else { return self.text.clone() };
            let mut out = String::with_capacity('…'.len_utf8() + tail.len());
            out.push('…');
            out.push_str(tail);
            return out;
        }
        if self.count > 1 { format!("{} ×{}", self.text, self.count) } else { self.text.clone() }
    }
}

/// Groups key presses into caps.
#[derive(Default)]
pub(crate) struct Keycaps {
    caps: Vec<Cap>,
    next: u64,
}

impl Keycaps {
    /// A logical key from the script.
    pub(crate) fn key(&mut self, t: f64, ev: &KeyEvent) {
        if matches!(ev.key, Key::Modifier { pressed: false, .. }) { return; }
        let (label, typing) = key_label(ev);
        self.push(t, label, typing);
    }

    /// A chord (a global shortcut or a physical key press).
    pub(crate) fn chord(&mut self, t: f64, shortcut: &crate::Shortcut) {
        let name = shortcut.to_string();
        let key = name.rsplit_once('+').map_or(name.as_str(), |(_, k)| k);
        let mut label = key_table::modifier_glyphs(shortcut.modifiers());
        label.push_str(&key_table::overlay_named_label(key));
        self.push(t, label, false);
    }

    fn push(&mut self, t: f64, label: String, typing: bool) {
        if let Some(last) = self.caps.last_mut()
            && t - last.last <= BURST
            && last.typing == typing
            && (typing || last.text == label)
        {
            if typing { last.text.push_str(&label) } else { last.count += 1 }
            last.last = t;
            return;
        }
        self.caps.push(Cap { id: self.next, text: label, typing, count: 1, last: t });
        self.next += 1;
    }

    /// The caps on screen at `t`, oldest first; forgets those that have left.
    pub(crate) fn visible(&mut self, t: f64) -> Vec<Cap> {
        self.caps.retain(|c| t - c.last < HOLD);
        let skip = self.caps.len().saturating_sub(SHOWN);
        self.caps[skip..].to_vec()
    }
}

/// The cap text for a key, and whether it is plain typing (no ⌘, ⌃ or ⌥).
fn key_label(ev: &KeyEvent) -> (String, bool) {
    let m = ev.mods;
    let chord = m.cmd || m.ctrl || m.alt || m.logo;
    // Borrowed for the fixed labels: only the title-cased text and `F<n>` allocate, as the
    // glyphs and the label are joined into `out` below.
    let key: std::borrow::Cow<'_, str> = match &ev.key {
        Key::Text(s) if !chord => return (s.clone(), true),
        Key::Text(s) if s == " " => "␣".into(),
        Key::Text(s) => key_table::title_case(s).into(),
        Key::Command(c) => {
            let mods = Mods { cmd: true, ..m };
            let mut out = key_table::modifier_glyphs(mods);
            out.push(if *c == ' ' { '␣' } else { key_table::cap_char(*c) });
            return (out, false);
        }
        Key::Function(n) => format!("F{n}").into(),
        // Its own flag is already in `mods`.
        Key::Modifier { modifier: crate::Modifier::Fn, .. } => "fn".into(),
        Key::Modifier { modifier: crate::Modifier::AltGraph, .. } => "AltGr".into(),
        Key::Modifier { modifier: crate::Modifier::HyperLeft | crate::Modifier::HyperRight, .. } => "Hyper".into(),
        Key::Modifier { modifier: crate::Modifier::MetaLeft | crate::Modifier::MetaRight, .. } => "Meta".into(),
        Key::Modifier { .. } => return (key_table::modifier_glyphs(m), false),
        other => key_table::overlay_key_label(other).unwrap_or("").into(),
    };
    let mut out = key_table::modifier_glyphs(m);
    out.push_str(&key);
    (out, false)
}

#[cfg(any(debug_assertions, feature = "keys-overlay"))]
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Scene {
    caps: Vec<(u64, String)>,
    ripples: Vec<(u64, f32, f32)>,
    corner: Corner,
    dark: bool,
}

/// `--keys-theme`: dark or light caps, or (None) whichever matches the app's theme.
#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
pub(crate) fn parse_theme(s: &str) -> Option<Option<bool>> {
    Some(match s {
        "auto" => None,
        "light" => Some(false),
        "dark" => Some(true),
        _ => return None,
    })
}

#[cfg(any(debug_assertions, feature = "keys-overlay"))]
/// The overlay's own runtime: caps and ripples as keyed elements whose enter and exit run on
/// the motion system's springs.
pub(crate) struct Overlay {
    rt: Box<Runtime<Scene>>,
    keys: Option<Keycaps>,
    #[allow(clippy::type_complexity)]
    ripples: Option<(Vec<(u64, f32, f32, f64)>, u64)>,
    theme: Option<bool>,
}

#[cfg(any(debug_assertions, feature = "keys-overlay"))]
impl Overlay {
    #[cfg(test)]
    pub(crate) fn new(size: (f32, f32), scale: f32, keys: Option<Corner>, theme: Option<bool>, pointer: bool) -> Overlay {
        Self::try_new(size, scale, keys, theme, pointer).unwrap()
    }

    pub(crate) fn try_new(size: (f32, f32), scale: f32, keys: Option<Corner>, theme: Option<bool>, pointer: bool) -> Result<Overlay, String> {
        let scene = Scene { corner: keys.unwrap_or_default(), ..Scene::default() };
        let mut text = crate::text::TextSystem::default();
        text.set_respect_user_font_smoothing(false);
        let rt = Runtime::boxed(Box::new(scene), view, size, Env::new(true, scale), text);
        Ok(Overlay { rt, keys: keys.map(|_| Keycaps::default()), ripples: pointer.then(|| (Vec::new(), 0)), theme })
    }

    pub(crate) fn set_srgb_blend(&mut self, enabled: bool) {
        self.rt.set_srgb_blend(enabled);
    }

    pub(crate) fn key(&mut self, t: f64, ev: &KeyEvent) {
        if let Some(k) = &mut self.keys { k.key(t, ev) }
    }

    pub(crate) fn chord(&mut self, t: f64, shortcut: &crate::Shortcut) {
        if let Some(k) = &mut self.keys { k.chord(t, shortcut) }
    }

    pub(crate) fn press(&mut self, t: f64, x: f32, y: f32) {
        if let Some((ripples, next)) = &mut self.ripples {
            ripples.push((*next, x, y, t));
            *next += 1;
        }
    }

    /// Advances to `t` (`dt` after the last frame) over an app that is `app_dark`, and returns
    /// the instances to draw.
    pub(crate) fn frame(&mut self, t: f64, dt: f64, app_dark: bool) -> &mut Runtime<Scene> {
        let dark = self.theme.unwrap_or(app_dark);
        let caps = self.keys.as_mut().map(|k| k.visible(t).iter().map(|c| (c.id, c.label())).collect()).unwrap_or_default();
        let ripples = match &mut self.ripples {
            Some((r, _)) => { r.retain(|&(.., t0)| t - t0 < RIPPLE); r.iter().map(|&(id, x, y, _)| (id, x, y)).collect() }
            None => Vec::new(),
        };
        let s = &self.rt.state;
        if s.caps != caps || s.ripples != ripples || s.dark != dark {
            self.rt.update(move |s, _| { s.caps = caps; s.ripples = ripples; s.dark = dark; });
        }
        self.rt.frame(dt);
        &mut self.rt
    }
}

#[cfg(any(debug_assertions, feature = "keys-overlay"))]
fn view(s: &Scene, _: &mut Cx<Scene>) -> El {
    let caps = col().gap(8.0).children(s.caps.iter().map(|(id, label)| cap(*id, label, s.dark)));
    let m = Some(MARGIN);
    let caps = match s.corner {
        Corner::BottomLeft => caps.items_start().pin(m, None, None, m),
        Corner::Bottom => caps.items_center().pin(Some(0.0), None, Some(0.0), m),
        Corner::BottomRight => caps.items_end().pin(None, None, m, m),
        Corner::TopLeft => caps.items_start().pin(m, m, None, None),
        Corner::Top => caps.items_center().pin(Some(0.0), m, Some(0.0), None),
        Corner::TopRight => caps.items_end().pin(None, m, m, None),
    };
    el().w_full().h_full().child(caps).children(s.ripples.iter().map(|&(id, x, y)| ripple(id, x, y)))
}

#[cfg(any(debug_assertions, feature = "keys-overlay"))]
fn cap(id: u64, label: &str, dark: bool) -> El {
    // Blending is linear, so a dark cap needs a high alpha to read as dark over light content.
    let (fill, border, ink, shadow) = if dark {
        (oklcha(0.22, 0.0, 0.0, 0.96), oklcha(1.0, 0.0, 0.0, 0.16), Color::WHITE, 0.4)
    } else {
        (oklcha(0.99, 0.0, 0.0, 0.96), oklcha(0.0, 0.0, 0.0, 0.12), oklcha(0.2, 0.0, 0.0, 1.0), 0.18)
    };
    el().key(format!("cap-{id}")).px(12.0).py(6.0).radius(9.0)
        .fill(fill)
        .border(1.0, border)
        .shadow(4.0, 14.0, oklcha(0.0, 0.0, 0.0, shadow))
        .child(text(label).font(crate::TextStyle::new(18.0, 600.0)).color(ink))
        // Leaving caps keep their slot as it collapses, so the rest slide instead of jumping.
        .transition(Transition::asymmetric(Transition::scale(0.85), Transition::opacity()).hold_layout())
}

#[cfg(any(debug_assertions, feature = "keys-overlay"))]
fn ripple(id: u64, x: f32, y: f32) -> El {
    const R: f32 = 14.0;
    el().key(format!("ripple-{id}")).absolute(x - R, y - R).size(2.0 * R, 2.0 * R).radius(R)
        // Mid grey with a white rim and a dark halo reads over light and dark apps alike.
        .fill(oklcha(0.5, 0.0, 0.0, 0.3))
        .border(2.0, oklcha(1.0, 0.0, 0.0, 0.95))
        .shadow(0.0, 6.0, oklcha(0.0, 0.0, 0.0, 0.55))
        .transition(Transition::asymmetric(Transition::scale(0.4), Transition::scale(2.2)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(c: &str) -> KeyEvent { KeyEvent { key: Key::Text(c.into()), mods: Mods::default() } }

    fn labels(k: &mut Keycaps, t: f64) -> Vec<String> { k.visible(t).iter().map(Cap::label).collect() }

    #[test]
    fn bursts_of_typing_share_one_cap_and_chords_get_their_own() {
        let mut k = Keycaps::default();
        for (i, c) in "Hi there".chars().enumerate() { k.key(0.1 * i as f64, &typed(&c.to_string())); }
        assert_eq!(labels(&mut k, 0.8), ["Hi there"]);
        let cmd_k = KeyEvent { key: Key::Command('k'), mods: Mods { cmd: true, ..Mods::default() } };
        k.key(0.9, &cmd_k);
        k.key(1.0, &typed("x"));
        let cmd_k = if cfg!(target_os = "macos") { "⌘K" } else { "⌃K" };
        assert_eq!(labels(&mut k, 1.0), ["Hi there", cmd_k, "x"], "a chord ends the burst");
        // A pause longer than the burst starts a new cap.
        k.key(2.1, &typed("y"));
        assert_eq!(labels(&mut k, 2.1), [cmd_k, "x", "y"], "and the oldest leaves early: at most three show");
        assert_eq!(labels(&mut k, 4.1), Vec::<String>::new(), "every cap fades once its hold ends");
    }

    #[test]
    fn repeated_chords_count_and_named_keys_use_glyphs() {
        let mut k = Keycaps::default();
        let down = KeyEvent { key: Key::Down, mods: Mods::default() };
        for i in 0..3 { k.key(0.2 * i as f64, &down); }
        let shift_tab = KeyEvent { key: Key::Tab, mods: Mods { shift: true, ..Mods::default() } };
        k.key(0.6, &shift_tab);
        let all = KeyEvent { key: Key::Text(" ".into()), mods: Mods { ctrl: true, alt: true, shift: true, cmd: true, logo: true } };
        k.key(0.7, &all);
        assert_eq!(labels(&mut k, 0.7), ["↓ ×3", "⇧⇥", "⌃⌥⇧⌘␣"]);
        k.chord(0.8, &"cmd+space".parse().unwrap());
        k.key(0.9, &KeyEvent { key: Key::Escape, mods: Mods::default() });
        k.key(1.0, &KeyEvent { key: Key::Enter, mods: Mods::default() });
        // `cmd` in a `Shortcut` is always `Super` (`⌘` in the overlay); `mod` is the platform primary.
        assert_eq!(labels(&mut k, 1.0), ["⌘␣", "⎋", "↩"]);
        k.chord(1.1, &"mod+space".parse().unwrap());
        let primary = if cfg!(target_os = "macos") { "⌘" } else { "⌃" };
        assert_eq!(labels(&mut k, 1.1), ["⎋".into(), "↩".into(), format!("{primary}␣")]);
        k.chord(1.2, &"printscreen".parse().unwrap());
        k.chord(1.3, &"ctrl+printscreen".parse().unwrap());
        assert_eq!(labels(&mut k, 1.3), [format!("{primary}␣"), "PrtSc".into(), "⌃PrtSc".into()]);
    }

    #[test]
    fn key_names_are_title_case_and_letters_capitals() {
        let mut k = Keycaps::default();
        k.chord(0.0, &"alt+shift+k".parse().unwrap());
        k.chord(0.1, &"alt+f12".parse().unwrap());
        let ctrl = |s: &str| KeyEvent { key: Key::Text(s.into()), mods: Mods { ctrl: true, ..Mods::default() } };
        k.key(0.2, &ctrl("SPACE"));
        assert_eq!(labels(&mut k, 0.2), ["⌥⇧K", "⌥F12", "⌃Space"]);
        assert_eq!((key_table::title_case("ı"), key_table::title_case("ß"), key_table::title_case("capslock")), ("ı".into(), "ß".into(), "Capslock".into()));
    }

    #[test]
    fn long_typing_elides_its_start_and_spaces_alone_show_as_glyphs() {
        let mut k = Keycaps::default();
        for (i, c) in "the quick brown fox jumps over".chars().enumerate() { k.key(0.05 * i as f64, &typed(&c.to_string())); }
        assert_eq!(labels(&mut k, 1.5), ["…ck brown fox jumps over"]);
        let mut k = Keycaps::default();
        k.key(0.0, &typed(" "));
        assert_eq!(labels(&mut k, 0.0), ["␣"]);
    }

    #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
    #[test]
    fn corners_and_themes_parse() {
        assert_eq!(Corner::parse("top-right"), Some(Corner::TopRight));
        assert_eq!(Corner::parse("middle"), None);
        assert_eq!((parse_theme("auto"), parse_theme("light"), parse_theme("dark"), parse_theme("blue")),
            (Some(None), Some(Some(false)), Some(Some(true)), None));
    }

    #[cfg(any(debug_assertions, feature = "keys-overlay"))]
    #[test]
    fn leaving_cap_collapses_its_slot_without_overlapping_the_next_cap() {
        let mut ov = Overlay::new((400.0, 300.0), 1.0, Some(Corner::BottomLeft), Some(true), false);
        ov.key(0.0, &KeyEvent { key: Key::Escape, mods: Mods::default() });
        ov.key(0.1, &KeyEvent { key: Key::Enter, mods: Mods::default() });
        ov.key(0.2, &KeyEvent { key: Key::Tab, mods: Mods::default() });
        let mut t = 0.2;
        for _ in 0..45 {
            t += 1.0 / 60.0;
            ov.frame(t, 1.0 / 60.0, true);
        }
        let init_h = ov.rt.presented("cap-0").expect("cap-0 visible").0[3];
        assert!(init_h > 20.0);
        // A fourth cap pushes cap-0 out while cap-1 and cap-2 remain.
        ov.key(t, &KeyEvent { key: Key::Down, mods: Mods::default() });
        let mut saw_shrunk = false;
        for f in 0..30 {
            t += 1.0 / 60.0;
            let rt = ov.frame(t, 1.0 / 60.0, true);
            let Some((c0, _)) = rt.presented("cap-0") else { break };
            let (c1, _) = rt.presented("cap-1").expect("cap-1 remains");
            assert!(c0[1] + c0[3] <= c1[1] + 0.5, "f={f}: leaving cap-0 {:?} overlapped cap-1 {:?}", c0, c1);
            if c0[3] < init_h * 0.7 {
                saw_shrunk = true;
            }
        }
        assert!(saw_shrunk, "leaving keycap should collapse its height as it exits");
    }
}

/// Without `keys-overlay` in a release build: no overlay can exist, so its runtime isn't linked.
#[cfg(not(any(debug_assertions, feature = "keys-overlay")))]
pub(crate) struct Overlay(std::convert::Infallible);

#[cfg(not(any(debug_assertions, feature = "keys-overlay")))]
impl Overlay {
    pub(crate) fn try_new(_: (f32, f32), _: f32, _: Option<Corner>, _: Option<bool>, _: bool) -> Result<Overlay, String> {
        Err("--keys and --pointer need Rune's `keys-overlay` feature in a release build (rune = { ..., features = [\"keys-overlay\"] }); debug builds always have it".into())
    }
    pub(crate) fn set_srgb_blend(&mut self, _: bool) { match self.0 {} }
    pub(crate) fn key(&mut self, _: f64, _: &KeyEvent) { match self.0 {} }
    pub(crate) fn chord(&mut self, _: f64, _: &crate::Shortcut) { match self.0 {} }
    pub(crate) fn press(&mut self, _: f64, _: f32, _: f32) { match self.0 {} }
    pub(crate) fn frame(&mut self, _: f64, _: f64, _: bool) -> &mut Runtime<Scene> { match self.0 {} }
}

/// The type the overlay's frame names; never built without the feature.
#[cfg(not(any(debug_assertions, feature = "keys-overlay")))]
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Scene;