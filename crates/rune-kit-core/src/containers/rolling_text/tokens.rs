//! A label split into the tokens rolling-number animates: each number's digits by place around
//! its decimal point, its grouping separators, decimal point, sign and currency, and the
//! graphemes of the prose around the numbers.
//!
//! A digit's key is its place (`n0d0` the ones of the label's first number, `n0d-1` its
//! tenths), so "5" → "15" keeps the ones wheel and "$9.9" → "$10.9" keeps the tenths. A symbol's
//! key carries its text, so "+" → "-" is a new token in the same role (`identity`), which
//! crossfades instead of rolling. Prose graphemes get their keys from [`super::memory`], which
//! matches them to the previous label.

use unicode_segmentation::UnicodeSegmentation;

/// What a token is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A digit, rolling on a 0–9 wheel.
    Digit(u8),
    /// A grouping separator ("," in "1,000"): fades in once the digit beside it rises.
    Group,
    /// A sign, currency or decimal point: crossfades when its role changes glyph.
    Symbol,
    /// A grapheme of the prose around the numbers, in literal segment `seg`.
    Literal { seg: usize },
}

impl Kind {
    pub fn digit(self) -> Option<u8> {
        if let Kind::Digit(d) = self { Some(d) } else { None }
    }
}

/// One token of the label, in reading order.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Token {
    /// Stable within the label: numeric tokens by role and place, literals filled in by
    /// [`super::memory`].
    pub key: String,
    /// The role a replacement shares ("n0s" for the first number's sign).
    pub identity: String,
    pub text: String,
    pub kind: Kind,
    /// Byte offset of the grapheme in the label.
    pub at: usize,
}

/// A number's displayed magnitude: its integer digits without leading zeros, and its fraction.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Magnitude {
    pub int: String,
    pub frac: String,
}

impl Magnitude {
    /// Which way the displayed number moved, ignoring its sign (rolling-number's `direction`):
    /// a negative number growing in magnitude rolls up, as its digits do.
    pub fn trend(&self, next: &Magnitude) -> i32 {
        if self.int.len() != next.int.len() {
            return if next.int.len() > self.int.len() { 1 } else { -1 };
        }
        if self.int != next.int {
            return if next.int > self.int { 1 } else { -1 };
        }
        let n = self.frac.len().max(next.frac.len());
        let a = self.frac.bytes().chain(std::iter::repeat(b'0')).take(n);
        let b = next.frac.bytes().chain(std::iter::repeat(b'0')).take(n);
        b.cmp(a) as i32
    }
}

/// The label as tokens, each number's magnitude, and the literal segments: the prose before
/// the first number, between numbers and after the last, as (byte, grapheme).
pub(crate) struct Split {
    pub tokens: Vec<Token>,
    pub numbers: Vec<Magnitude>,
    pub segments: Vec<Vec<(usize, String)>>,
}

const CURRENCY: &[&str] = &["$", "€", "£", "¥", "₹", "₩", "₽", "₺", "₪", "฿"];
const SIGNS: &[&str] = &["+", "-", "−"];

fn is_digit(g: &str) -> bool {
    g.len() == 1 && g.as_bytes()[0].is_ascii_digit()
}

/// Whether the label holds right-to-left or bidi-control text. Its glyphs can't be set one cell
/// at a time without changing their visual order, so it shows as one text, as rolling-number
/// leaves such a value unanimated.
pub(crate) fn bidi(text: &str) -> bool {
    if text.is_ascii() {
        return false;
    }
    text.chars().any(|c| matches!(c as u32, 0x0590..=0x08FF | 0x200E | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0xFB1D..=0xFEFF))
}

pub(crate) fn split(text: &str) -> Split {
    let g: Vec<(usize, &str)> = if text.is_ascii() && !text.as_bytes().contains(&b'\r') {
        (0..text.len()).map(|i| (i, &text[i..i + 1])).collect()
    } else {
        text.grapheme_indices(true).collect()
    };
    let digit_at = |k: usize| g.get(k).is_some_and(|(_, s)| is_digit(s));
    let word_at = |k: usize| {
        g.get(k).is_some_and(|(_, s)| {
            if s.is_ascii() {
                s.bytes().all(|b| b.is_ascii_alphanumeric())
            } else {
                s.chars().all(char::is_alphanumeric)
            }
        })
    };
    let mut tokens = Vec::with_capacity(g.len());
    let mut numbers = Vec::new();
    let mut segments: Vec<Vec<(usize, String)>> = vec![Vec::new()];
    let mut i = 0;
    while i < g.len() {
        // A number: [sign] [currency] digits (,ddd)* [.digits]. A sign follows no word ("x-1").
        let sign = SIGNS.contains(&g[i].1) && (i == 0 || !word_at(i - 1));
        let mut j = i + usize::from(sign);
        let currency = g.get(j).is_some_and(|(_, s)| CURRENCY.contains(s));
        j += usize::from(currency);
        if !digit_at(j) {
            let seg = segments.len() - 1;
            segments[seg].push((g[i].0, g[i].1.to_owned()));
            tokens.push(Token { key: String::new(), identity: String::new(), text: g[i].1.to_owned(), kind: Kind::Literal { seg }, at: g[i].0 });
            i += 1;
            continue;
        }
        let start = j;
        let mut int_end = j;
        while digit_at(int_end) {
            int_end += 1;
        }
        // Grouping separators sit before exactly three digits.
        while g.get(int_end).is_some_and(|(_, s)| *s == ",") && (1..=3).all(|k| digit_at(int_end + k)) && !digit_at(int_end + 4) {
            int_end += 4;
        }
        let decimal = g.get(int_end).is_some_and(|(_, s)| *s == ".") && digit_at(int_end + 1);
        let mut end = int_end;
        if decimal {
            end += 1;
            while digit_at(end) {
                end += 1;
            }
        }
        let n = numbers.len();
        let int_digits = g[start..int_end].iter().filter(|(_, s)| is_digit(s)).count();
        let mut mag = Magnitude {
            int: String::with_capacity(int_digits),
            frac: String::with_capacity(if decimal { end - int_end - 1 } else { 0 }),
        };
        let token = |key: String, identity: String, (at, s): (usize, &str), kind: Kind| Token {
            key,
            identity,
            text: s.to_owned(),
            kind,
            at,
        };
        if sign {
            let identity = format!("n{n}s");
            let mut key = String::with_capacity(identity.len() + g[i].1.len());
            key.push_str(&identity);
            key.push_str(g[i].1);
            tokens.push(token(key, identity, g[i], Kind::Symbol));
        }
        if currency {
            let k = start - 1;
            let identity = format!("n{n}c");
            let mut key = String::with_capacity(identity.len() + g[k].1.len());
            key.push_str(&identity);
            key.push_str(g[k].1);
            tokens.push(token(key, identity, g[k], Kind::Symbol));
        }
        let mut place = int_digits as i32;
        for (k, &(at, s)) in g.iter().enumerate().take(int_end).skip(start) {
            if digit_at(k) {
                place -= 1;
                mag.int.push_str(s);
                let key = format!("n{n}d{place}");
                tokens.push(token(key.clone(), key, (at, s), Kind::Digit(s.as_bytes()[0] - b'0')));
            } else {
                let key = format!("n{n}g{place}");
                tokens.push(token(key.clone(), key, (at, s), Kind::Group));
            }
        }
        if decimal {
            let key = format!("n{n}p");
            tokens.push(token(key.clone(), key, g[int_end], Kind::Symbol));
            for (f, &(at, s)) in g[int_end + 1..end].iter().enumerate() {
                let place = -(f as i32) - 1;
                mag.frac.push_str(s);
                let key = format!("n{n}d{place}");
                tokens.push(token(key.clone(), key, (at, s), Kind::Digit(s.as_bytes()[0] - b'0')));
            }
        }
        let leading_zeros = mag.int.bytes().take_while(|&b| b == b'0').count();
        if leading_zeros == mag.int.len() {
            if mag.int.is_empty() {
                mag.int.push('0');
            } else {
                mag.int.truncate(1);
            }
        } else if leading_zeros > 0 {
            mag.int.drain(..leading_zeros);
        }
        numbers.push(mag);
        segments.push(Vec::new());
        i = end;
    }
    Split { tokens, numbers, segments }
}
