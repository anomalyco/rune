//! A label split into the tokens rolling-number animates: each number's digits by place around
//! its decimal point, its grouping separators, decimal point, sign and currency, and the
//! graphemes of the prose around the numbers.
//!
//! A digit's key is its place (`n0d0` the ones of the label's first number, `n0d-1` its
//! tenths), so "5" → "15" keeps the ones wheel and "$9.9" → "$10.9" keeps the tenths. A symbol's
//! key carries its text, so "+" → "-" is a new token in the same role (`identity`), which
//! crossfades instead of rolling. Prose graphemes get their keys from [`super::memory`], which
//! matches them to the previous label.

use rune::text::segmenter::grapheme_indices;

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

/// The role a symbol shares when replaced (`n{num}s`, `n{num}c`, `n{num}p`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RoleIdentity {
    Sign(usize),
    Currency(usize),
    Decimal(usize),
}

/// Compact stack-allocated key for a token, avoiding per-token `format!` allocations.
///
/// Formats to the exact strings used for surviving columns (`n0d0`, `n0d-1`, `n0g3`, `n0p`,
/// `n0s-`, `n0c$`, `l1`), or `""` while a literal awaits assignment in [`super::memory`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RoleKey {
    Unassigned,
    Literal(u64),
    Sign { num: usize, glyph: char },
    Currency { num: usize, glyph: char },
    Digit { num: usize, place: i32 },
    Group { num: usize, place: i32 },
    Decimal { num: usize },
}

impl RoleKey {
    /// Index of the owning number within the label, or `None` for literals.
    #[inline]
    pub(crate) fn number_index(self) -> Option<usize> {
        match self {
            Self::Sign { num, .. }
            | Self::Currency { num, .. }
            | Self::Digit { num, .. }
            | Self::Group { num, .. }
            | Self::Decimal { num } => Some(num),
            Self::Unassigned | Self::Literal(_) => None,
        }
    }

    /// Shared replacement role for [`Kind::Symbol`] tokens, or `None` otherwise.
    #[inline]
    pub(crate) fn symbol_identity(self) -> Option<RoleIdentity> {
        match self {
            Self::Sign { num, .. } => Some(RoleIdentity::Sign(num)),
            Self::Currency { num, .. } => Some(RoleIdentity::Currency(num)),
            Self::Decimal { num } => Some(RoleIdentity::Decimal(num)),
            Self::Unassigned | Self::Literal(_) | Self::Digit { .. } | Self::Group { .. } => None,
        }
    }

    /// Formats this key into a stack buffer (`40` bytes covers the worst case: `n` + 20-digit
    /// `usize` + `d` + 11-byte `i32::MIN` = 33 bytes).
    pub(crate) fn fmt_into(self, buf: &mut [u8; 40]) -> &str {
        let len = match self {
            Self::Unassigned => 0,
            Self::Literal(id) => {
                buf[0] = b'l';
                1 + write_u64_ascii(&mut buf[1..], id)
            }
            Self::Sign { num, glyph } => write_num_char(buf, num, b's', glyph),
            Self::Currency { num, glyph } => write_num_char(buf, num, b'c', glyph),
            Self::Digit { num, place } => write_num_place(buf, num, b'd', place),
            Self::Group { num, place } => write_num_place(buf, num, b'g', place),
            Self::Decimal { num } => {
                buf[0] = b'n';
                let pos = 1 + write_u64_ascii(&mut buf[1..], num as u64);
                buf[pos] = b'p';
                pos + 1
            }
        };
        std::str::from_utf8(&buf[..len]).expect("UTF-8 role key")
    }

    /// Allocates the exact column key string for a surviving owned `Col`.
    #[inline]
    pub(crate) fn to_string_key(self) -> String {
        if matches!(self, Self::Unassigned) {
            return String::new();
        }
        let mut buf = [0u8; 40];
        self.fmt_into(&mut buf).to_owned()
    }
}

#[inline]
fn write_u64_ascii(dst: &mut [u8], mut n: u64) -> usize {
    let mut tmp = [0u8; 20];
    let mut i = tmp.len();
    loop {
        i -= 1;
        tmp[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let len = tmp.len() - i;
    dst[..len].copy_from_slice(&tmp[i..]);
    len
}

#[inline]
fn write_i32_ascii(dst: &mut [u8], n: i32) -> usize {
    if n < 0 {
        dst[0] = b'-';
        1 + write_u64_ascii(&mut dst[1..], u64::from(n.unsigned_abs()))
    } else {
        write_u64_ascii(dst, n as u64)
    }
}

#[inline]
fn write_num_char(buf: &mut [u8; 40], num: usize, tag: u8, glyph: char) -> usize {
    buf[0] = b'n';
    let mut pos = 1 + write_u64_ascii(&mut buf[1..], num as u64);
    buf[pos] = tag;
    pos += 1;
    pos + glyph.encode_utf8(&mut buf[pos..]).len()
}

#[inline]
fn write_num_place(buf: &mut [u8; 40], num: usize, tag: u8, place: i32) -> usize {
    buf[0] = b'n';
    let mut pos = 1 + write_u64_ascii(&mut buf[1..], num as u64);
    buf[pos] = tag;
    pos += 1;
    pos + write_i32_ascii(&mut buf[pos..], place)
}

/// One token of the label, in reading order, borrowing its grapheme slice from the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Token<'a> {
    /// Stable within the label: numeric tokens by role and place, literals assigned by
    /// [`super::memory`].
    pub role: RoleKey,
    pub text: &'a str,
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

/// The label as borrowed tokens, each number's magnitude, and the literal segments: the prose
/// before the first number, between numbers and after the last, as (byte, grapheme).
pub(crate) struct Split<'a> {
    pub tokens: Vec<Token<'a>>,
    pub numbers: Vec<Magnitude>,
    pub segments: Vec<Vec<(usize, &'a str)>>,
}

const CURRENCY: &[char] = &['$', '€', '£', '¥', '₹', '₩', '₽', '₺', '₪', '฿'];
const SIGNS: &[char] = &['+', '-', '−'];

#[inline]
fn is_digit(g: &str) -> bool {
    g.len() == 1 && g.as_bytes()[0].is_ascii_digit()
}

#[inline]
fn single_char_in(s: &str, set: &[char]) -> Option<char> {
    let mut chars = s.chars();
    let ch = chars.next()?;
    (chars.next().is_none() && set.contains(&ch)).then_some(ch)
}

enum Graphemes<'a> {
    /// ASCII input without `\r` (keeps `\r\n` on the Unicode segmenter as one extended cluster).
    Ascii(&'a str),
    Unicode(Vec<(usize, &'a str)>),
}

impl<'a> Graphemes<'a> {
    #[inline]
    fn new(text: &'a str) -> Self {
        if text.is_ascii() && !text.as_bytes().contains(&b'\r') {
            Self::Ascii(text)
        } else {
            Self::Unicode(grapheme_indices(text).collect())
        }
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Ascii(s) => s.len(),
            Self::Unicode(v) => v.len(),
        }
    }

    #[inline]
    fn at(&self, k: usize) -> (usize, &'a str) {
        match self {
            Self::Ascii(s) => (k, &s[k..k + 1]),
            Self::Unicode(v) => v[k],
        }
    }

    #[inline]
    fn digit_at(&self, k: usize) -> bool {
        match self {
            Self::Ascii(s) => s.as_bytes().get(k).is_some_and(u8::is_ascii_digit),
            Self::Unicode(v) => v.get(k).is_some_and(|(_, s)| is_digit(s)),
        }
    }

    #[inline]
    fn is_ascii_byte_at(&self, k: usize, byte: u8) -> bool {
        match self {
            Self::Ascii(s) => s.as_bytes().get(k).copied() == Some(byte),
            Self::Unicode(v) => v.get(k).is_some_and(|(_, s)| s.len() == 1 && s.as_bytes()[0] == byte),
        }
    }

    #[inline]
    fn word_at(&self, k: usize) -> bool {
        match self {
            Self::Ascii(s) => s.as_bytes().get(k).is_some_and(u8::is_ascii_alphanumeric),
            Self::Unicode(v) => v.get(k).is_some_and(|(_, s)| {
                if s.is_ascii() {
                    s.bytes().all(|b| b.is_ascii_alphanumeric())
                } else {
                    s.chars().all(char::is_alphanumeric)
                }
            }),
        }
    }

    #[inline]
    fn sign_at(&self, k: usize) -> Option<char> {
        match self {
            Self::Ascii(s) => match s.as_bytes().get(k).copied() {
                Some(b'+') => Some('+'),
                Some(b'-') => Some('-'),
                _ => None,
            },
            Self::Unicode(v) => v.get(k).and_then(|(_, s)| single_char_in(s, SIGNS)),
        }
    }

    #[inline]
    fn currency_at(&self, k: usize) -> Option<char> {
        match self {
            Self::Ascii(s) => (s.as_bytes().get(k).copied() == Some(b'$')).then_some('$'),
            Self::Unicode(v) => v.get(k).and_then(|(_, s)| single_char_in(s, CURRENCY)),
        }
    }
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

pub(crate) fn split_borrowed(text: &str) -> Split<'_> {
    let g = Graphemes::new(text);
    let len = g.len();
    let mut tokens = Vec::with_capacity(len);
    let mut numbers = Vec::new();
    let mut segments: Vec<Vec<(usize, &str)>> = Vec::with_capacity(2);
    segments.push(Vec::new());
    let mut i = 0;
    while i < len {
        // A number: [sign] [currency] digits (,ddd)* [.digits]. A sign follows no word ("x-1").
        let sign = g.sign_at(i).filter(|_| i == 0 || !g.word_at(i - 1));
        let mut j = i + usize::from(sign.is_some());
        let currency = g.currency_at(j);
        j += usize::from(currency.is_some());
        if !g.digit_at(j) {
            let seg = segments.len() - 1;
            let (at, s) = g.at(i);
            segments[seg].push((at, s));
            tokens.push(Token { role: RoleKey::Unassigned, text: s, kind: Kind::Literal { seg }, at });
            i += 1;
            continue;
        }
        let start = j;
        let mut int_end = j;
        while g.digit_at(int_end) {
            int_end += 1;
        }
        // Grouping separators sit before exactly three digits.
        let mut groups = 0usize;
        while g.is_ascii_byte_at(int_end, b',')
            && g.digit_at(int_end + 1)
            && g.digit_at(int_end + 2)
            && g.digit_at(int_end + 3)
            && !g.digit_at(int_end + 4)
        {
            int_end += 4;
            groups += 1;
        }
        let decimal = g.is_ascii_byte_at(int_end, b'.') && g.digit_at(int_end + 1);
        let mut end = int_end;
        if decimal {
            end += 1;
            while g.digit_at(end) {
                end += 1;
            }
        }
        let n = numbers.len();
        let int_digits = int_end - start - groups;
        let mut mag = Magnitude {
            int: String::with_capacity(int_digits),
            frac: String::with_capacity(if decimal { end - int_end - 1 } else { 0 }),
        };
        if let Some(glyph) = sign {
            let (at, s) = g.at(i);
            tokens.push(Token { role: RoleKey::Sign { num: n, glyph }, text: s, kind: Kind::Symbol, at });
        }
        if let Some(glyph) = currency {
            let (at, s) = g.at(start - 1);
            tokens.push(Token { role: RoleKey::Currency { num: n, glyph }, text: s, kind: Kind::Symbol, at });
        }
        let mut place = int_digits as i32;
        for k in start..int_end {
            let (at, s) = g.at(k);
            if g.digit_at(k) {
                place -= 1;
                mag.int.push_str(s);
                let digit = s.as_bytes()[0] - b'0';
                tokens.push(Token { role: RoleKey::Digit { num: n, place }, text: s, kind: Kind::Digit(digit), at });
            } else {
                tokens.push(Token { role: RoleKey::Group { num: n, place }, text: s, kind: Kind::Group, at });
            }
        }
        if decimal {
            let (at, s) = g.at(int_end);
            tokens.push(Token { role: RoleKey::Decimal { num: n }, text: s, kind: Kind::Symbol, at });
            for k in int_end + 1..end {
                let place = -((k - int_end - 1) as i32) - 1;
                let (at, s) = g.at(k);
                mag.frac.push_str(s);
                let digit = s.as_bytes()[0] - b'0';
                tokens.push(Token { role: RoleKey::Digit { num: n, place }, text: s, kind: Kind::Digit(digit), at });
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

#[cfg(test)]
pub(crate) struct OwnedToken {
    pub key: String,
    pub text: String,
}

#[cfg(test)]
pub(crate) struct OwnedSplit {
    pub tokens: Vec<OwnedToken>,
    pub numbers: Vec<Magnitude>,
    pub segments: Vec<Vec<(usize, String)>>,
}

#[cfg(test)]
pub(crate) fn split(text: &str) -> OwnedSplit {
    let s = split_borrowed(text);
    OwnedSplit {
        tokens: s
            .tokens
            .into_iter()
            .map(|t| OwnedToken { key: t.role.to_string_key(), text: t.text.to_owned() })
            .collect(),
        numbers: s.numbers,
        segments: s
            .segments
            .into_iter()
            .map(|seg| seg.into_iter().map(|(at, g)| (at, g.to_owned())).collect())
            .collect(),
    }
}
