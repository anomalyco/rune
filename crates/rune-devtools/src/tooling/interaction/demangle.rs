//! Zero-dependency, panic-free Rust symbol demangler in alternate (`{:#}`) mode (legacy + v0).
//! Returns unrecognized, malformed, non-ASCII, or excessively nested symbols unchanged.

#![forbid(unsafe_code)]

use std::borrow::Cow;

const MAX_DEPTH: u8 = 128;
const MAX_OUT: usize = 8_192;
const MAX_STEPS: usize = 32_768;
const BASIC_KEYS: &[u8] = b"abcdefhijlmnopstuvxyz";
const BASIC_VALS: &str =
    "i8 bool char f64 str f32 u8 isize usize i32 u32 i128 u128 _ i16 u16 () ... i64 u64 !";
const ESC: &[&str] = &["SP@", "BP*", "RF&", "LT<", "GT>", "LP(", "RP)", "C,"];

/// Demangles `symbol` in alternate (`{:#}`) format, stripping crate hashes, ThinLTO
/// `.llvm.<HEX>` suffixes, and optional leading `_` (Mach-O) prefixes.
#[doc(hidden)] pub fn demangle_alt(symbol: &str) -> String {
    let s = match symbol.split_once(".llvm.") {
        Some((h, t))
            if !t.is_empty()
                && t.bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'A'..=b'F' | b'@')) =>
        {
            h
        }
        _ => symbol,
    };
    let out = legacy(s).or_else(|| v0(s));
    out.unwrap_or_else(|| symbol.to_owned())
}

fn lower_hex(b: u8) -> bool {
    b.is_ascii_digit() || matches!(b, b'a'..=b'f')
}
fn push(out: &mut String, s: &str) -> Option<()> {
    (out.len().checked_add(s.len())? <= MAX_OUT).then(|| out.push_str(s))
}
fn strip_any<'a>(s: &'a str, ps: &[&str]) -> Option<&'a str> {
    ps.iter().find_map(|p| s.strip_prefix(p))
}
fn finish(mut out: String, sfx: &str) -> Option<String> {
    let ok = sfx.is_empty() || (sfx.starts_with('.') && sfx.bytes().all(|b| b.is_ascii_graphic()));
    ok.then_some(())?;
    push(&mut out, sfx).map(|()| out)
}
fn decode_punycode(raw: &str, steps: &mut usize) -> Option<String> {
    let (ascii, puny) = raw.rsplit_once('_').unwrap_or(("", raw));
    if puny.is_empty() || ascii.len() > MAX_OUT {
        return None;
    }
    let mut chars: Vec<char> = ascii.chars().collect();
    let mut bytes = ascii.len();
    let mut iter = puny.bytes().peekable();
    let (mut damp, mut bias, mut i, mut n) = (700u64, 72u64, 0u64, 0x80u64);
    loop {
        let (mut delta, mut w, mut k) = (0u64, 1u64, 0u64);
        loop {
            *steps = steps.checked_add(1).filter(|&s| s <= MAX_STEPS)?;
            k = k.checked_add(36)?;
            let t = k.saturating_sub(bias).clamp(1, 26);
            let d = match iter.next()? {
                b @ b'a'..=b'z' => b - b'a',
                b @ b'0'..=b'9' => b - b'0' + 26,
                _ => return None,
            };
            let d = u64::from(d);
            delta = delta.checked_add(d.checked_mul(w)?)?;
            if d < t {
                break;
            }
            w = w.checked_mul(36 - t)?;
        }
        let len = u64::try_from(chars.len()).ok()?.checked_add(1)?;
        i = i.checked_add(delta)?;
        n = n.checked_add(i / len)?;
        i %= len;
        let c = char::from_u32(u32::try_from(n).ok()?)?;
        bytes = bytes.checked_add(c.len_utf8())?;
        (bytes <= MAX_OUT).then_some(())?;
        let at = usize::try_from(i).ok()?;
        let shift = chars.len().checked_sub(at)?.checked_add(1)?;
        *steps = steps.checked_add(shift).filter(|&s| s <= MAX_STEPS)?;
        chars.insert(at, c);
        i = i.checked_add(1)?;
        if iter.peek().is_none() {
            return Some(chars.into_iter().collect());
        }
        delta /= damp;
        damp = 2;
        delta = delta.checked_add(delta / len)?;
        let mut bk = 0u64;
        while delta > 35 * 26 / 2 {
            delta /= 35;
            bk = bk.checked_add(36)?;
        }
        let adj = 36u64.checked_mul(delta)? / delta.checked_add(38)?;
        bias = bk.checked_add(adj)?;
    }
}
fn legacy_esc<'a>(esc: &str, buf: &'a mut [u8; 4]) -> Option<&'a str> {
    let m = ESC
        .iter()
        .find_map(|e| e.strip_prefix(esc).filter(|r| r.len() == 1));
    if m.is_some() {
        return m;
    }
    let h = esc.strip_prefix('u')?;
    (!h.is_empty() && h.bytes().all(lower_hex)).then_some(())?;
    let c = char::from_u32(u32::from_str_radix(h, 16).ok()?).filter(|c| !c.is_control())?;
    Some(c.encode_utf8(buf))
}

fn legacy(s: &str) -> Option<String> {
    let mut rest = strip_any(s, &["__ZN", "_ZN", "ZN"]).filter(|r| r.is_ascii())?;
    let (mut out, mut count, mut buf) = (String::new(), 0usize, [0; 4]);
    while !rest.starts_with('E') {
        let d = rest.bytes().take_while(u8::is_ascii_digit).count();
        let len = (d > 0).then(|| rest.get(..d)?.parse::<usize>().ok())??;
        let end = d.checked_add(len)?;
        let (mut seg, next) = (rest.get(d..end)?, rest.get(end..)?);
        rest = next;
        let is_h = seg
            .strip_prefix('h')
            .is_some_and(|h| h.len() == 16 && h.bytes().all(lower_hex));
        if rest.starts_with('E') && is_h {
            continue;
        }
        push(&mut out, if count > 0 { "::" } else { "" })?;
        if seg.starts_with("_$") {
            seg = &seg[1..];
        }
        while let Some(i) = seg.find(['$', '.']) {
            if let Some(a) = seg.strip_prefix("..") {
                push(&mut out, "::")?;
                seg = a;
            } else if let Some(a) = seg.strip_prefix('$') {
                let found = a
                    .split_once('$')
                    .and_then(|(e, t)| Some((legacy_esc(e, &mut buf)?, t)));
                let Some((rep, t)) = found else { break };
                push(&mut out, rep)?;
                seg = t;
            } else {
                let n = i.max(1);
                push(&mut out, seg.get(..n)?)?;
                seg = seg.get(n..)?;
            }
        }
        push(&mut out, seg)?;
        count += 1;
    }
    if count > 0 {
        finish(out, rest.strip_prefix('E')?)
    } else {
        None
    }
}

fn v0(s: &str) -> Option<String> {
    let sym = strip_any(s, &["__R", "_R", "R"])?;
    (sym.is_ascii() && sym.as_bytes().first().is_some_and(u8::is_ascii_uppercase)).then_some(())?;
    let mut p = V0 {
        sym,
        ..Default::default()
    };
    p.path(true)?;
    if p.peek().is_some_and(|b| b.is_ascii_uppercase()) {
        p.muted = true;
        p.path(false)?;
    }
    finish(p.out, p.sym.get(p.pos..)?)
}

#[derive(Default)]
struct V0<'a> {
    sym: &'a str,
    pos: usize,
    depth: u8,
    lt_depth: u32,
    steps: usize,
    muted: bool,
    out: String,
}

impl<'a> V0<'a> {
    fn peek(&self) -> Option<u8> {
        self.sym.as_bytes().get(self.pos).copied()
    }
    fn eat(&mut self, b: u8) -> bool {
        (self.peek() == Some(b)).then(|| self.pos += 1).is_some()
    }
    fn next(&mut self) -> Option<u8> {
        self.steps = (self.steps < MAX_STEPS).then_some(self.steps + 1)?;
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }
    fn put(&mut self, s: &str) -> Option<()> {
        if self.muted {
            return Some(());
        }
        push(&mut self.out, s)
    }
    fn opt(&mut self, on: bool, f: impl FnOnce(&mut Self) -> Option<()>) -> Option<()> {
        if on { f(self) } else { Some(()) }
    }
    fn nested(&mut self, f: impl FnOnce(&mut Self) -> Option<()>) -> Option<()> {
        self.depth = (self.depth < MAX_DEPTH).then_some(self.depth + 1)?;
        let res = f(self);
        self.depth -= 1;
        res
    }
    fn int62(&mut self) -> Option<u64> {
        if self.eat(b'_') {
            return Some(0);
        }
        let mut x = 0u64;
        while !self.eat(b'_') {
            let d = match self.next()? {
                b @ b'0'..=b'9' => b - b'0',
                b @ b'a'..=b'z' => b - b'a' + 10,
                b @ b'A'..=b'Z' => b - b'A' + 36,
                _ => return None,
            };
            x = x.checked_mul(62)?.checked_add(u64::from(d))?;
        }
        x.checked_add(1)
    }
    fn opt62(&mut self, t: u8) -> Option<u64> {
        if !self.eat(t) {
            return Some(0);
        }
        self.int62()?.checked_add(1)
    }
    fn ident(&mut self) -> Option<Cow<'a, str>> {
        let puny = self.eat(b'u');
        let first = self.next()?;
        let mut len = first.is_ascii_digit().then(|| usize::from(first - b'0'))?;
        while len != 0
            && let Some(b) = self.peek().filter(u8::is_ascii_digit)
        {
            self.pos += 1;
            len = len.checked_mul(10)?.checked_add(usize::from(b - b'0'))?;
        }
        self.eat(b'_');
        let raw = self.sym.get(self.pos..self.pos.checked_add(len)?)?;
        self.pos += len;
        if puny {
            decode_punycode(raw, &mut self.steps).map(Cow::Owned)
        } else {
            Some(Cow::Borrowed(raw))
        }
    }
    fn backref(&mut self, f: impl FnOnce(&mut Self) -> Option<()>) -> Option<()> {
        self.steps = (self.steps < MAX_STEPS).then_some(self.steps + 1)?;
        let start = self.pos.checked_sub(1)?;
        let idx = usize::try_from(self.int62()?).ok().filter(|&i| i < start)?;
        if self.muted {
            return Some(());
        }
        let saved = std::mem::replace(&mut self.pos, idx);
        let res = self.nested(f);
        self.pos = saved;
        res
    }
    fn list(&mut self, sep: &str, mut f: impl FnMut(&mut Self) -> Option<()>) -> Option<usize> {
        let mut n = 0;
        while !self.eat(b'E') {
            self.put(if n > 0 { sep } else { "" })?;
            f(self)?;
            n += 1;
        }
        Some(n)
    }
    fn lifetime(&mut self, lt: u64) -> Option<()> {
        if self.muted || lt == 0 {
            return self.put("'_");
        }
        let d = u64::from(self.lt_depth).checked_sub(lt)?;
        if d < 26 {
            return self.put(&format!("'{}", (b'a' + d as u8) as char));
        }
        self.put(&format!("'_{d}"))
    }
    fn binder(&mut self, f: impl FnOnce(&mut Self) -> Option<()>) -> Option<()> {
        let n = u32::try_from(self.opt62(b'G')?).ok()?;
        if self.muted || n == 0 {
            return f(self);
        }
        let saved = self.lt_depth;
        saved.checked_add(n)?;
        self.put("for<")?;
        for i in 0..n {
            self.lt_depth += 1;
            self.put(if i > 0 { ", " } else { "" })?;
            self.lifetime(1)?;
        }
        let res = self.put("> ").and_then(|()| f(self));
        self.lt_depth = saved;
        res
    }
    fn path(&mut self, in_value: bool) -> Option<()> {
        self.nested(|p| match p.next()? {
            b'C' => {
                p.opt62(b's')?;
                let id = p.ident()?;
                p.put(&id)
            }
            b'N' => {
                let ns = p.next()?;
                ns.is_ascii_alphabetic().then_some(())?;
                p.path(in_value)?;
                let (dis, id) = (p.opt62(b's')?, p.ident()?);
                if ns.is_ascii_lowercase() {
                    return p.put(&format!("{}{id}", if id.is_empty() { "" } else { "::" }));
                }
                let mut buf = [0; 4];
                let k = match ns {
                    b'C' => "closure",
                    b'S' => "shim",
                    _ => (ns as char).encode_utf8(&mut buf),
                };
                let sep = if id.is_empty() { "" } else { ":" };
                p.put(&format!("::{{{k}{sep}{id}#{dis}}}"))
            }
            t @ (b'M' | b'X' | b'Y') => {
                if t != b'Y' {
                    p.opt62(b's')?;
                    let saved = std::mem::replace(&mut p.muted, true);
                    let r = p.path(false);
                    p.muted = saved;
                    r?;
                }
                p.put("<").and_then(|()| p.ty())?;
                p.opt(t != b'M', |q| q.put(" as ").and_then(|()| q.path(false)))?;
                p.put(">")
            }
            b'I' => {
                p.path(in_value)?;
                p.put(if in_value { "::<" } else { "<" })?;
                p.list(", ", Self::arg)?;
                p.put(">")
            }
            b'B' => p.backref(|q| q.path(in_value)),
            _ => None,
        })
    }
    fn arg(&mut self) -> Option<()> {
        if self.eat(b'L') {
            let lt = self.int62()?;
            return self.lifetime(lt);
        }
        if self.eat(b'K') {
            self.konst()
        } else {
            self.ty()
        }
    }
    fn ty(&mut self) -> Option<()> {
        let tag = self.next()?;
        if let Some(i) = BASIC_KEYS.iter().position(|&b| b == tag) {
            return self.put(BASIC_VALS.split(' ').nth(i)?);
        }
        self.nested(|p| match tag {
            b'R' | b'Q' => {
                p.put("&")?;
                let lt = if p.eat(b'L') { p.int62()? } else { 0 };
                p.opt(lt != 0, |q| q.lifetime(lt).and_then(|()| q.put(" ")))?;
                p.put(if tag == b'Q' { "mut " } else { "" })?;
                p.ty()
            }
            b'P' | b'O' => {
                p.put(if tag == b'P' { "*const " } else { "*mut " })?;
                p.ty()
            }
            b'A' | b'S' => {
                p.put("[").and_then(|()| p.ty())?;
                p.opt(tag == b'A', |q| q.put("; ").and_then(|()| q.konst()))?;
                p.put("]")
            }
            b'T' => {
                let n = p.put("(").and_then(|()| p.list(", ", Self::ty))?;
                p.put(if n == 1 { ",)" } else { ")" })
            }
            b'F' => p.binder(|q| {
                let uns = q.eat(b'U');
                q.put(if uns { "unsafe " } else { "" })?;
                if q.eat(b'K') {
                    let ok = q.peek() != Some(b'u');
                    let a = if q.eat(b'C') {
                        Cow::Borrowed("C")
                    } else {
                        ok.then(|| q.ident())??
                    };
                    (!a.is_empty()).then_some(())?;
                    q.put(&format!("extern \"{}\" ", a.replace('_', "-")))?;
                }
                q.put("fn(")?;
                q.list(", ", Self::ty)?;
                q.put(")")?;
                let ret = !q.eat(b'u');
                q.opt(ret, |r| r.put(" -> ").and_then(|()| r.ty()))
            }),
            b'D' => {
                p.put("dyn ")?;
                p.binder(|q| q.list(" + ", Self::dyn_trait).map(|_| ()))?;
                let lt = p.eat(b'L').then(|| p.int62())??;
                p.opt(lt != 0, |q| q.put(" + ").and_then(|()| q.lifetime(lt)))
            }
            b'B' => p.backref(Self::ty),
            _ => {
                p.pos -= 1;
                p.path(false)
            }
        })
    }
    fn path_maybe_open(&mut self) -> Option<bool> {
        if self.eat(b'B') {
            let mut open = false;
            self.backref(|p| {
                open = p.path_maybe_open()?;
                Some(())
            })?;
            Some(open)
        } else if self.eat(b'I') {
            self.path(false)?;
            self.put("<")?;
            self.list(", ", Self::arg)?;
            Some(true)
        } else {
            self.path(false)?;
            Some(false)
        }
    }
    fn dyn_trait(&mut self) -> Option<()> {
        let mut open = self.path_maybe_open()?;
        while self.eat(b'p') {
            let id = self.ident()?;
            self.put(&format!("{}{id} = ", if open { ", " } else { "<" }))?;
            open = true;
            let k = self.eat(b'K');
            self.opt(k, Self::konst)?;
            self.opt(!k, Self::ty)?;
        }
        self.put(if open { ">" } else { "" })
    }
    fn hex(&mut self) -> Option<&'a str> {
        let start = self.pos;
        while !self.eat(b'_') {
            lower_hex(self.next()?).then_some(())?;
        }
        self.sym.get(start..self.pos - 1)
    }
    fn konst(&mut self) -> Option<()> {
        self.nested(|p| match p.next()? {
            b'p' => p.put("_"),
            t if b"htmyojaslxni".contains(&t) => {
                let neg = b"aslxni".contains(&t) && p.eat(b'n');
                p.put(if neg { "-" } else { "" })?;
                let h = p.hex().filter(|h| !h.is_empty())?;
                match u64::from_str_radix(h, 16) {
                    Ok(v) => p.put(&v.to_string()),
                    Err(_) => p.put(&format!("0x{h}")),
                }
            }
            b'b' => {
                let i = p.hex()?.parse::<usize>().ok()?;
                p.put(*["false", "true"].get(i)?)
            }
            b'c' => {
                let c = char::from_u32(u32::from_str_radix(p.hex()?, 16).ok()?)?;
                p.put(&format!("'{}'", c.escape_debug()))
            }
            b'B' => p.backref(Self::konst),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{BASIC_VALS, MAX_DEPTH, demangle_alt};

    const CASES: &[&str] = &[
        "_ZN4testE => test | ZN3foo3barE => foo::bar | _RCs123_3foo => foo | RC1a => a",
        "__ZN3std6thread5sleep17h0123456789abcdefE => std::thread::sleep | _ZN3foo3barE.cold.0 => foo::bar.cold.0",
        "_ZN3foo17h0123456789abcdefE.llvm.1A2B3C@0 => foo | _ZN5h123417h0123456789ABCDEFE => h1234::h0123456789ABCDEF",
        "_ZN27_$LT$Foo$u20$as$u20$Bar$GT$3bazE => <Foo as Bar>::baz | _ZN3foo28_$u7b$$u7b$closure$u7d$$u7d$E => foo::{{closure}}",
        "_ZN23$SP$$BP$$RF$$LP$$RP$$C$E => @*&(), | _ZN35$u22$$u27$$u2b$$u3b$$u5b$$u5d$$u7e$E => \"'+;[]~",
        "_ZN6$u3b1$6a..b.c5$u00$7$LT..xyE => α::a::b.c::$u00$::$LT..xy | _RNvC1au7caf_dma => a::café | _RNvC1au7_caf_dma => a::café | _RNvCs1_1a0 => a",
        "_RNqCs4fqI2P2rA04_11utf8_identsu30____7hkackfecea1cbdathfdh9hlq6y => utf8_idents::საჭმელად_გემრიელი_სადილი",
        "_RMC1aTIC2TrbEDB4_p1AlEL_E => <(Tr<bool>, dyn Tr<bool, A = i32>)> | _RMC1aTC2TrDB4_p1AlEL_E => <(Tr, dyn Tr<A = i32>)> | _RMC1aTIC2TrbEDB4_EL_E => <(Tr<bool>, dyn Tr<bool>)> | _RMC1aTIC2TrbEB4_DBb_p1AlEL_E => <(Tr<bool>, Tr<bool>, dyn Tr<bool, A = i32>)>",
        "__RNvCs1mieHSqJ4qC_1m11local_thing => m::local_thing | _RNvCs1_1a1bCs2_1c.cold.0 => a::b.cold.0",
        "_RNCNvC1a1f0 => a::f::{closure#0} | _RNCNvC1a1fs_0 => a::f::{closure#1} | _RNSNvC1a1f6vtable => a::f::{shim:vtable#0}",
        "_RNvMs_C1aC1T3foo => <T>::foo | _RNvMMC1aFG_RL0_eEuC1S3foo => <S>::foo | _RNvYC1SC2Tr3baz => <S as Tr>::baz",
        "_RNvXs0_C1aNtB5_1SNtB5_2Tr3bar => <a::S as a::Tr>::bar | _RINvC1m1fC1TB7_E => m::f::<T, T> | _RINvC1a1fINtC1a3VeclEE => a::f::<a::Vec<i32>>",
        "_RMC1aTRL_eQL_jPhOlShAhj10_TETlEE => <(&str, &mut usize, *const u8, *mut i32, [u8], [u8; 16], (), (i32,))>",
        "_RMC1aFG_RL0_eEu => <for<'a> fn(&'a str)> | _RMC1aFUKClEl => <unsafe extern \"C\" fn(i32) -> i32>",
        "_RMC1aFK8C_unwindEu => <extern \"C-unwind\" fn()> | _RMC1aDIC2TrbEp1AjEL_ => <dyn Tr<bool, A = usize>>",
        "_RIC1fKpKb1_Kb0_Kin2a_Kc61_E => f::<_, true, false, -42, 'a'> | _RIC1fKj10_KB4_E => f::<16, 16>",
    ];

    #[test]
    fn legacy_v0_and_invalid() {
        for group in CASES {
            for case in group.split(" | ") {
                let (input, expected) = case.split_once(" => ").unwrap();
                assert_eq!(demangle_alt(input), expected, "input: {input}");
            }
        }
        let all = format!("<({})>", BASIC_VALS.replace(' ', ", "));
        assert_eq!(demangle_alt("_RMC1aTabcdefhijlmnopstuvxyzE"), all);
        let bad = " main __semwait_signal ReadFile foo.llvm.1234 _ZNE _ZN17h0123456789abcdefE _ZN5fooE _ZN3foo _ZN3fooEjunk _ZN99999999999999999999999E _ZN2éE _R _Rfoo _RC99a _RNvC1a1bjunk _RMC0TB_E _RIC1fB9_E _RIC1fKjn1_E _RIC1fKj_E _RNvCs1_1au0 _RNvCs1_1au2a_ _RNvCs1_1au3a_! _RNvCs1_1au5_ab_1c _RNvC1au7caf_DMA _RNvC1au14_9999999999999a _RNvC1au6_99999a _RMC1aFGu _RMC1aDC2ItE _RMC1aRL0_e";
        for s in bad.split(' ') {
            assert_eq!(demangle_alt(s), s, "bad: {s}");
        }
        let deep = format!("_RMC1a{}u", "R".repeat(usize::from(MAX_DEPTH) + 2));
        assert_eq!(demangle_alt(&deep), deep);
    }
}
