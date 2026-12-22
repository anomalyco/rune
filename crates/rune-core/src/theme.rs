//! Themes as data. A theme file names a palette and, per appearance, semantic tokens that point
//! at palette entries (or literal colours) plus plain numbers. Apps resolve the tokens they use
//! once into their own typed struct; the framework bakes in no brand.
//!
//! ```json
//! { "name": "Example",
//!   "blend": { "mode": "srgb", "over": "bg" },
//!   "palette": { "grey-50": "#ffffff", "alpha-dark-10": "#0000001a" },
//!   "light": { "bg": "grey-50", "border": "alpha-dark-10" },
//!   "dark":  { "bg": "#161616",  "border": "#ffffff1a" },
//!   "numbers": { "radius-panel": 10 } }
//! ```
//!
//! `blend.mode = "srgb"`: the theme's translucent tokens are authored for sRGB-space blending,
//! as a browser composites them. Windows blend that way by default (`App::srgb_blend`), so the
//! tokens resolve as authored. In a window that blends in linear light (`srgb_blend(false)`)
//! each translucent token is re-solved ([`srgb_equivalent`]) so that, composited over the `over`
//! token's colour, it gives the pixel a browser would; over other surfaces it stays close.
//! Tokens resolve for the blend mode of the window building the view ([`blends_srgb`]).

use std::cell::Cell;

// Token names come from the app's own theme JSON and are read on every themed paint: trusted
// keys, Fx hashing.
use crate::HashMap;

#[cfg(feature = "json")]
use rune_json::{Node, Value};

pub use crate::color::{ Color, hex, srgb_decode, srgb_encode };

#[derive(Clone, Debug)]
pub struct Theme {
    pub name: String,
    pub dark: bool,
    blend_bg: Option<Color>,
    /// As authored; translucent ones resolve per blend mode when read.
    colors: HashMap<String, Color>,
    numbers: HashMap<String, f32>,
}

crate::tls::thread_local! {
    static SRGB: Cell<bool> = const { Cell::new(true) };
}

/// Whether colours resolve for sRGB-space blending on this thread: the blend mode of the
/// runtime building or painting a view here (`App::srgb_blend`, `Tx::set_srgb_blend`,
/// `Runtime::set_srgb_blend`), and true, the windows' default, outside one.
pub fn blends_srgb() -> bool {
    SRGB.with(Cell::get)
}

/// Runs `f` with colours resolving for `srgb` blending, then restores the mode before it, e.g.
/// to build a theme's tokens for a window in the other mode.
pub fn with_blend<R>(srgb: bool, f: impl FnOnce() -> R) -> R {
    let _mode = scope(srgb);
    f()
}

/// Holds a blend mode for [`blends_srgb`] until dropped, then restores the one before it.
#[doc(hidden)]
#[must_use]
pub struct Scope(bool);

#[doc(hidden)]
pub fn scope(srgb: bool) -> Scope {
    Scope(SRGB.with(|c| c.replace(srgb)))
}

impl Drop for Scope {
    fn drop(&mut self) {
        SRGB.with(|c| c.set(self.0));
    }
}

/// `c`, authored for sRGB blending (as CSS colours are), as it should be painted over the
/// opaque `bg` in the current blend mode ([`blends_srgb`]): unchanged when blending in sRGB,
/// its alpha re-solved with [`srgb_equivalent`] when blending in linear light.
pub fn for_blend(c: Color, bg: Color) -> Color {
    if blends_srgb() { c } else { srgb_equivalent(c, bg) }
}

/// Compensate a translucent colour authored for sRGB blending, for a known opaque backdrop,
/// in a window that blends in linear light (`App::srgb_blend(false)`); [`for_blend`] applies
/// it only then. Input/output RGB remain linear and unchanged; only alpha is re-solved. Neutral foreground
/// and background pairs match sRGB source-over exactly (apart from output quantization).
/// Chromatic pairs use a luminance-weighted least-squares fit: one alpha cannot generally
/// match three channels. `bg.a` must be 1; HDR, translucent/unknown backdrops, overlapping
/// paints and group fades are not equivalent. Recompute from the *current authored alpha*
/// during animation: multiplying the solved alpha afterwards is not the same operation.
/// This is a CPU colour helper, with no extra GPU resources or passes.
pub fn srgb_equivalent(c: Color, bg: Color) -> Color {
    if c.a >= 0.999 || c.a <= 0.0 {
        return c;
    }
    let ch = |cv: f32, bv: f32| {
        let t = c.a * srgb_encode(cv) + (1.0 - c.a) * srgb_encode(bv);
        (srgb_decode(t), cv, bv)
    };
    let parts = [ch(c.r, bg.r), ch(c.g, bg.g), ch(c.b, bg.b)];
    let w = [0.2126, 0.7152, 0.0722];
    let (mut num, mut den) = (0.0, 0.0);
    for (i, (t, cv, bv)) in parts.into_iter().enumerate() {
        let d = cv - bv;
        num += w[i] * d * (t - bv);
        den += w[i] * d * d;
    }
    let a = if den > 1e-9 { (num / den).clamp(0.0, 1.0) } else { c.a };
    Color { a, ..c }
}

/// Builds a theme error message off the parse success path.
#[cfg(feature = "json")]
#[cold]
#[inline(never)]
fn theme_err(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

#[cfg(feature = "json")]
fn collect_last_wins<'a, V>(
    len: usize,
    iter: impl IntoIterator<Item = (&'a str, Option<V>)>,
) -> HashMap<&'a str, V> {
    let mut map = HashMap::with_capacity_and_hasher(len, Default::default());
    for (k, opt_v) in iter {
        if let Some(v) = opt_v {
            map.insert(k, v);
        } else {
            map.remove(k);
        }
    }
    map
}

#[cfg(feature = "json")]
fn build_theme<'a, P, T, N>(
    name: Option<&'a str>,
    blend_mode: Option<&'a str>,
    blend_over: Option<&'a str>,
    palette: Option<(usize, P)>,
    tokens: (usize, T),
    numbers: Option<(usize, N)>,
    dark: bool,
) -> Result<Theme, String>
where
    P: IntoIterator<Item = (&'a str, Option<&'a str>)>,
    T: IntoIterator<Item = (&'a str, Option<&'a str>)>,
    N: IntoIterator<Item = (&'a str, Option<f64>)>,
{
    let palette_strs =
        palette.map_or_else(HashMap::default, |(len, iter)| collect_last_wins(len, iter));
    let (tokens_len, tokens_iter) = tokens;
    let token_strs = collect_last_wins(tokens_len, tokens_iter);
    let resolve = |val: &str| -> Result<Color, String> {
        if let Some(c) = hex(val) {
            return Ok(c);
        }
        let p = palette_strs
            .get(val)
            .copied()
            .ok_or_else(|| theme_err(format_args!("theme: unknown colour {val:?}")))?;
        hex(p).ok_or_else(|| theme_err(format_args!("theme: bad hex {p:?} for {val:?}")))
    };
    let mut colors =
        HashMap::with_capacity_and_hasher(token_strs.len() + palette_strs.len(), Default::default());
    for (&k, &s) in &palette_strs {
        if let Some(c) = hex(s) {
            colors.insert(k.to_owned(), c);
        }
    }
    for (k, s) in token_strs {
        colors.insert(
            k.to_owned(),
            resolve(s).map_err(|mut e| {
                e.push_str(" (token ");
                e.push_str(k);
                e.push(')');
                e
            })?,
        );
    }
    let blend_bg = if blend_mode == Some("srgb") {
        colors.get(blend_over.unwrap_or("")).copied()
    } else {
        None
    };
    let numbers = if let Some((len, iter)) = numbers {
        let deduped = collect_last_wins(len, iter);
        let mut map = HashMap::with_capacity_and_hasher(deduped.len(), Default::default());
        for (k, f) in deduped {
            map.insert(k.to_owned(), f as f32);
        }
        map
    } else {
        HashMap::default()
    };
    let name = name.unwrap_or("theme").to_owned();
    Ok(Theme { name, dark, blend_bg, colors, numbers })
}

impl Theme {
    #[cfg(feature = "json")]
    pub fn from_json(src: &str, dark: bool) -> Result<Theme, String> {
        let doc = rune_json::parse(src).map_err(|e| theme_err(format_args!("theme: {e}")))?;
        let v = doc.root();
        let mode = if dark { "dark" } else { "light" };
        let tokens = v
            .get(mode)
            .and_then(|t| Some((t.len(), t.iter_object()?)))
            .ok_or_else(|| ["theme: no \"", mode, "\" section"].concat())?;
        let palette = v.get("palette").and_then(|p| Some((p.len(), p.iter_object()?)));
        let numbers = v.get("numbers").and_then(|n| Some((n.len(), n.iter_object()?)));
        let blend = v.get("blend");
        build_theme(
            v.get("name").and_then(Node::as_str),
            blend.and_then(|b| b.get("mode")).and_then(Node::as_str),
            blend.and_then(|b| b.get("over")).and_then(Node::as_str),
            palette.map(|(len, it)| (len, it.map(|(k, val)| (k, val.as_str())))),
            (tokens.0, tokens.1.map(|(k, val)| (k, val.as_str()))),
            numbers.map(|(len, it)| (len, it.map(|(k, val)| (k, val.as_f64())))),
            dark,
        )
    }

    /// [`Theme::from_json`] from the document already parsed, for a caller that reads more of it
    /// or builds both appearances from one parse.
    #[cfg(feature = "json")]
    pub fn from_value(v: &Value, dark: bool) -> Result<Theme, String> {
        let mode = if dark { "dark" } else { "light" };
        let tokens = v
            .get(mode)
            .and_then(Value::as_object)
            .ok_or_else(|| ["theme: no \"", mode, "\" section"].concat())?;
        let palette = v.get("palette").and_then(Value::as_object);
        let numbers = v.get("numbers").and_then(Value::as_object);
        let blend = v.get("blend");
        build_theme(
            v.get("name").and_then(Value::as_str),
            blend.and_then(|b| b.get("mode")).and_then(Value::as_str),
            blend.and_then(|b| b.get("over")).and_then(Value::as_str),
            palette.map(|p| (p.len(), p.iter().map(|(k, val)| (k.as_str(), val.as_str())))),
            (tokens.len(), tokens.iter().map(|(k, val)| (k.as_str(), val.as_str()))),
            numbers.map(|n| (n.len(), n.iter().map(|(k, val)| (k.as_str(), val.as_f64())))),
            dark,
        )
    }

    /// A colour token as the theme authors it, never re-solved for the blend mode, or None.
    pub fn authored(&self, name: &str) -> Option<Color> {
        self.colors.get(name).copied()
    }

    /// A colour token for the current blend mode ([`blends_srgb`]), or None.
    pub fn try_color(&self, name: &str) -> Option<Color> {
        self.colors.get(name).map(|&c| self.blended(c))
    }

    /// A colour token for the current blend mode ([`blends_srgb`]): as authored when blending in
    /// sRGB, re-solved over the theme's `blend.over` when blending linearly. Panics naming the closest tokens when it is missing.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn color(&self, name: &str) -> Color {
        match self.try_color(name) {
            Some(c) => c,
            None => self.missing_color(name),
        }
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    fn missing_color(&self, name: &str) -> ! {
        let tail = name.rsplit_once('-').map_or(name, |(_, t)| t);
        let mut near: Vec<&String> = self.colors.keys().filter(|k| k.contains(tail)).collect();
        crate::sort::small_sort_unstable_by(&mut near, |a, b| a < b);
        near.truncate(6);
        panic!("theme {:?} has no colour {name:?}; similar: {near:?}", self.name)
    }

    /// `c` at opacity `a`, re-solved when the window blends in linear light and the theme's
    /// colours are authored for sRGB blending.
    pub fn alpha(&self, c: Color, a: f32) -> Color {
        self.blended(c.alpha(a))
    }

    fn blended(&self, c: Color) -> Color {
        self.blend_bg.map_or(c, |bg| for_blend(c, bg))
    }

    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn num(&self, name: &str) -> f32 {
        match self.numbers.get(name) {
            Some(&n) => n,
            None => self.missing_number(name),
        }
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    fn missing_number(&self, name: &str) -> ! {
        panic!("theme {:?} has no number {name:?}", self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srgb_overlay_matches_browser_pixel() {
        let bg = hex("#161616").unwrap();
        let c = srgb_equivalent(hex("#ffffff0f").unwrap(), bg);
        // Browser: a·255 + (1 − a)·22 in sRGB bytes, a = 15/255.
        let a = 15.0 / 255.0;
        let want = srgb_decode((a * 255.0 + (1.0 - a) * 22.0) / 255.0);
        let got = c.a * c.r + (1.0 - c.a) * bg.r;
        assert!((got - want).abs() < 1e-4, "{got} vs {want}");
    }

    #[cfg(feature = "json")]
    #[test]
    fn from_json_matches_from_value() {
        let src = r##"{
            "name": "Demo",
            "blend": { "mode": "srgb", "over": "bg" },
            "palette": { "ink": "#111111", "ink": "#222222", "bad": "nope" },
            "dark": { "bg": "ink", "fg": "#ffffff", "ignored": 12 },
            "numbers": { "radius": 8 }
        }"##;
        let from_str = Theme::from_json(src, true).expect("parse from str");
        let parsed = rune_json::parse_owned(src).expect("parse owned");
        let from_val = Theme::from_value(&parsed, true).expect("parse from value");
        assert_eq!(from_str.name, "Demo");
        assert_eq!(from_str.name, from_val.name);
        assert_eq!(from_str.authored("bg"), hex("#222222"));
        assert_eq!(from_str.authored("bg"), from_val.authored("bg"));
        assert_eq!(from_str.authored("fg"), hex("#ffffff"));
        assert_eq!(from_str.num("radius"), 8.0);
        assert_eq!(from_str.num("radius"), from_val.num("radius"));
        assert_eq!(from_str.authored("bad"), None);
        assert!(Theme::from_json(src, false).is_err());
    }

    #[cfg(feature = "json")]
    #[test]
    fn duplicate_keys_keep_last_entry_before_validation() {
        let src = r##"{
            "palette": { "base": "#111111", "kept": "#333333", "kept": 0 },
            "dark": {
                "bg": "missing",
                "bg": "#ffffff",
                "base": "#222222",
                "base": 12,
                "overridden": "missing",
                "overridden": 99,
                "cleared": "#444444",
                "cleared": null
            },
            "numbers": { "radius": "bad", "radius": 12, "dropped": 4, "dropped": "nope" }
        }"##;
        let from_str = Theme::from_json(src, true).expect("last valid duplicate wins");
        let parsed = rune_json::parse_owned(src).expect("parse owned");
        let from_val = Theme::from_value(&parsed, true).expect("last valid duplicate wins");
        for theme in [&from_str, &from_val] {
            assert_eq!(theme.authored("bg"), hex("#ffffff"));
            assert_eq!(theme.authored("base"), hex("#111111"));
            assert_eq!(theme.authored("kept"), None);
            assert_eq!(theme.authored("overridden"), None);
            assert_eq!(theme.authored("cleared"), None);
            assert_eq!(theme.num("radius"), 12.0);
            assert_eq!(theme.numbers.get("dropped"), None);
        }
    }
}
