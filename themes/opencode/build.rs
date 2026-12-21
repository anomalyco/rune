//! Extracts the color and shadow tokens used by `rune_theme_opencode::kit` from `assets/theme.json`
//! into compact tables so callers that never read `THEME` or `theme()` can dead-strip the full JSON.

#![forbid(unsafe_code)]

use std::fmt::Write;
use std::fs;
use std::path::PathBuf;

type Res<T = ()> = Result<T, String>;
const MODES: [&str; 2] = ["light", "dark"];
const MAX_JSON_DEPTH: usize = 128;

const COLOR_KEYS: &[&str] = &[
    "background-base", "border-active", "border-base", "border-disabled", "border-hover", "border-weak-base",
    "icon-base", "icon-info-active", "icon-invert-base", "icon-strong-base", "icon-success-active",
    "icon-warning-active", "surface-base", "surface-float-base", "surface-raised-base", "surface-raised-base-hover",
    "surface-raised-stronger-non-alpha", "surface-weak", "text-base", "text-invert-strong", "text-strong", "text-weak",
    "v2-alpha-dark-100", "v2-alpha-dark-8", "v2-alpha-light-100", "v2-alpha-light-20", "v2-alpha-light-60",
    "v2-background-bg-accent", "v2-background-bg-base", "v2-background-bg-button-neutral",
    "v2-background-bg-contrast", "v2-background-bg-deep", "v2-background-bg-icon-button-contrast",
    "v2-background-bg-inverse", "v2-background-bg-layer-01", "v2-background-bg-layer-02", "v2-background-bg-layer-03",
    "v2-background-bg-layer-04", "v2-border-border-base", "v2-border-border-focus", "v2-border-border-muted",
    "v2-border-border-strong", "v2-grey-200", "v2-grey-300", "v2-icon-icon-accent", "v2-icon-icon-base",
    "v2-icon-icon-contrast", "v2-icon-icon-faint", "v2-icon-icon-inverse", "v2-icon-icon-muted",
    "v2-overlay-gradient-depth-overlay-depth-bot", "v2-overlay-gradient-depth-overlay-depth-top",
    "v2-overlay-simple-overlay-contrast-hover", "v2-overlay-simple-overlay-contrast-pressed",
    "v2-overlay-simple-overlay-hover", "v2-overlay-simple-overlay-pressed", "v2-overlay-simple-overlay-scrim",
    "v2-state-bg-danger", "v2-state-bg-info", "v2-state-bg-success", "v2-state-bg-warning", "v2-state-border-danger",
    "v2-state-border-info", "v2-state-border-success", "v2-state-border-warning", "v2-state-fg-danger",
    "v2-state-fg-info", "v2-state-fg-success", "v2-state-fg-warning", "v2-text-text-accent", "v2-text-text-base",
    "v2-text-text-contrast", "v2-text-text-faint", "v2-text-text-inverse", "v2-text-text-muted",
];
const OPT_COLOR_KEYS: &[&str] = &["icon-weaker", "surface-disabled", "surface-hover"];
const SHADOW_KEYS: [&str; 10] = [
    "v2-elevation-input", "v2-elevation-raised", "v2-elevation-floating", "v2-elevation-overlay",
    "v2-elevation-button-neutral", "v2-elevation-button-contrast", "v2-elevation-elements", "v2-elevation-switch-off",
    "v2-elevation-switch-on", "shadow-md",
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/theme.json");

    let src = fs::read_to_string("assets/theme.json").expect("read assets/theme.json");
    let p = parse_theme(&src).unwrap_or_else(|e| panic!("assets/theme.json: {e}"));
    assert!(!p.has_palette, "assets/theme.json defines a \"palette\" section; update build.rs");
    assert_eq!(p.blend[0].as_deref(), Some("srgb"), "assets/theme.json blend.mode must be \"srgb\"");
    assert_eq!(p.blend[1].as_deref(), Some("v2-background-bg-base"), "blend.over must be \"v2-background-bg-base\"");
    assert_eq!(p.saw_mode, [true, true], "assets/theme.json must define \"light\" and \"dark\" objects");

    let colors = std::array::from_fn(|m| std::array::from_fn(|i| {
        decode_hex(MODES[m], COLOR_KEYS[i], require(&p.colors[m][i], MODES[m], "token", COLOR_KEYS[i]))
    }));
    let opt = std::array::from_fn(|m| std::array::from_fn(|i| {
        p.opt[m][i].as_deref().map(|r| decode_hex(MODES[m], OPT_COLOR_KEYS[i], r))
    }));
    let shadows = std::array::from_fn(|m| std::array::from_fn(|i| {
        require(&p.shadows[m][i], MODES[m], "shadow", SHADOW_KEYS[i])
    }));
    let code = emit_code(&colors, &opt, &shadows);
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR must be set")).join("kit_tokens.rs");
    if fs::read(&out).ok().as_deref() != Some(code.as_bytes()) {
        fs::write(out, code).expect("write kit_tokens.rs");
    }
}

fn require<'a>(slot: &'a Option<String>, mode: &str, kind: &str, key: &str) -> &'a str {
    slot.as_deref().unwrap_or_else(|| panic!("assets/theme.json has no {mode} {kind} {key:?}"))
}

struct Parsed {
    has_palette: bool,
    blend: [Option<String>; 2],
    saw_mode: [bool; 2],
    colors: [[Option<String>; COLOR_KEYS.len()]; 2],
    opt: [[Option<String>; OPT_COLOR_KEYS.len()]; 2],
    shadows: [[Option<String>; SHADOW_KEYS.len()]; 2],
}

fn parse_theme(src: &str) -> Res<Parsed> {
    let mut p = Parsed {
        has_palette: false,
        blend: [None, None],
        saw_mode: [false; 2],
        colors: [const { [const { None }; COLOR_KEYS.len()] }; 2],
        opt: [const { [const { None }; OPT_COLOR_KEYS.len()] }; 2],
        shadows: [const { [const { None }; SHADOW_KEYS.len()] }; 2],
    };
    let mut scanner = Scanner { src, bytes: src.as_bytes(), pos: 0 };
    scanner.parse_object(|s, key| match key {
        "palette" => { p.has_palette = s.peek() == Some(b'{'); s.skip_value(0) }
        "blend" => read_fields(s, &["mode", "over"], &mut p.blend),
        "light" | "dark" => {
            let m = usize::from(key == "dark");
            p.colors[m].fill(None);
            p.opt[m].fill(None);
            p.saw_mode[m] = s.read_obj(|s, name| {
                if let Some(i) = COLOR_KEYS.iter().position(|&k| k == name) {
                    read_opt_str(s, &mut p.colors[m][i])
                } else if let Some(i) = OPT_COLOR_KEYS.iter().position(|&k| k == name) {
                    read_opt_str(s, &mut p.opt[m][i])
                } else {
                    s.skip_value(0)
                }
            })?;
            Ok(())
        }
        "shadows" => {
            p.shadows.iter_mut().for_each(|row| row.fill(None));
            s.read_obj(|s, mode| match MODES.iter().position(|&m| m == mode) {
                Some(m) => read_fields(s, &SHADOW_KEYS, &mut p.shadows[m]),
                None => s.skip_value(0),
            })?;
            Ok(())
        }
        _ => s.skip_value(0),
    })?;
    scanner.finish()?;
    Ok(p)
}

fn read_fields(s: &mut Scanner<'_>, keys: &[&str], out: &mut [Option<String>]) -> Res {
    out.fill(None);
    s.read_obj(|s, name| match keys.iter().position(|&k| k == name) {
        Some(i) => read_opt_str(s, &mut out[i]),
        None => s.skip_value(0),
    })?;
    Ok(())
}

fn read_opt_str(s: &mut Scanner<'_>, slot: &mut Option<String>) -> Res {
    if s.peek() == Some(b'"') { *slot = Some(s.parse_string()?); return Ok(()); }
    *slot = None;
    s.skip_value(0)
}

fn decode_hex(mode: &str, key: &str, raw: &str) -> u32 {
    let packed = raw.strip_prefix('#').filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit())).and_then(|h| {
        let v = u32::from_str_radix(h, 16).ok()?;
        match h.len() {
            3 => Some((((v >> 8) * 17) << 24) | ((((v >> 4) & 0xf) * 17) << 16) | (((v & 0xf) * 17) << 8) | 0xff),
            6 => Some((v << 8) | 0xff),
            8 => Some(v),
            _ => None,
        }
    });
    packed.unwrap_or_else(|| panic!("assets/theme.json {mode} token {key:?} has unsupported color {raw:?}"))
}

fn emit_code(
    colors: &[[u32; COLOR_KEYS.len()]; 2],
    opt: &[[Option<u32>; OPT_COLOR_KEYS.len()]; 2],
    shadows: &[[&str; SHADOW_KEYS.len()]; 2],
) -> String {
    let mut out = String::from("// Generated by build.rs from assets/theme.json. Do not edit.\n");
    for (prefix, keys) in [("", COLOR_KEYS), ("OPT_", OPT_COLOR_KEYS)] {
        for (i, key) in keys.iter().enumerate() {
            writeln!(out, "pub const {prefix}{}: usize = {i};", key.replace('-', "_").to_ascii_uppercase()).unwrap();
        }
    }
    writeln!(out, "pub const KIT_COLORS: [[u32; {}]; 2] = [", COLOR_KEYS.len()).unwrap();
    for row in colors {
        let hex = |v: &u32| format!("0x{:04x}_{:04x},", v >> 16, v & 0xffff);
        let body: Vec<String> = row.chunks(8).map(|c| c.iter().map(hex).collect::<Vec<_>>().join(" ")).collect();
        writeln!(out, "    [\n        {}\n    ],", body.join("\n        ")).unwrap();
    }
    writeln!(out, "];\npub const KIT_OPT_COLORS: [[Option<u32>; {}]; 2] = [", OPT_COLOR_KEYS.len()).unwrap();
    for row in opt {
        let fmt = |v: u32| format!("Some(0x{:04x}_{:04x})", v >> 16, v & 0xffff);
        let line: Vec<String> = row.iter().map(|&o| o.map_or_else(|| "None".to_owned(), fmt)).collect();
        writeln!(out, "    [{}],", line.join(", ")).unwrap();
    }
    writeln!(out, "];\npub const KIT_SHADOWS: [[&str; {}]; 2] = [", SHADOW_KEYS.len()).unwrap();
    for row in shadows {
        let body: Vec<String> = row.iter().map(|s| format!("        {s:?},")).collect();
        writeln!(out, "    [\n{}\n    ],", body.join("\n")).unwrap();
    }
    out.push_str("];\n");
    out
}

struct Scanner<'a> { src: &'a str, bytes: &'a [u8], pos: usize }

impl Scanner<'_> {
    fn err(&self, msg: &str) -> String { format!("invalid JSON at byte {}: {msg}", self.pos) }
    fn peek(&mut self) -> Option<u8> {
        while matches!(self.bytes.get(self.pos), Some(b' ' | b'\t' | b'\n' | b'\r')) { self.pos += 1; }
        self.bytes.get(self.pos).copied()
    }
    fn eat(&mut self, b: u8) -> bool { if self.bytes.get(self.pos) == Some(&b) { self.pos += 1; true } else { false } }
    fn expect(&mut self, b: u8) -> Res {
        if self.peek() == Some(b) { self.pos += 1; Ok(()) } else { Err(self.err(&format!("expected '{}'", b as char))) }
    }
    fn finish(&mut self) -> Res { if self.peek().is_none() { Ok(()) } else { Err(self.err("trailing characters")) } }
    fn read_obj(&mut self, f: impl FnMut(&mut Self, &str) -> Res) -> Res<bool> {
        if self.peek() != Some(b'{') { self.skip_value(0)?; return Ok(false); }
        self.parse_object(f)?;
        Ok(true)
    }
    fn parse_seq(&mut self, open: u8, close: u8, mut item: impl FnMut(&mut Self) -> Res) -> Res {
        self.expect(open)?;
        if self.peek() == Some(close) { self.pos += 1; return Ok(()); }
        loop {
            item(self)?;
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b) if b == close => { self.pos += 1; return Ok(()); }
                _ => return Err(self.err(&format!("expected ',' or '{}'", close as char))),
            }
        }
    }
    fn parse_object(&mut self, mut f: impl FnMut(&mut Self, &str) -> Res) -> Res {
        self.parse_seq(b'{', b'}', |s| { let k = s.parse_string()?; s.expect(b':')?; f(s, &k) })
    }
    fn parse_string(&mut self) -> Res<String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let start = self.pos;
            while self.bytes.get(self.pos).is_some_and(|&c| c >= 0x20 && c != b'"' && c != b'\\') { self.pos += 1; }
            let Some(&b) = self.bytes.get(self.pos) else { return Err(self.err("unterminated string")); };
            let seg = &self.src[start..self.pos];
            self.pos += 1;
            match b {
                b'"' => return Ok(if out.is_empty() { seg.to_owned() } else { out.push_str(seg); out }),
                b'\\' => { out.push_str(seg); out.push(self.parse_escape()?); }
                _ => return Err(self.err("unescaped control character")),
            }
        }
    }
    fn parse_escape(&mut self) -> Res<char> {
        let Some(&esc) = self.bytes.get(self.pos) else { return Err(self.err("truncated escape")); };
        self.pos += 1;
        match esc {
            b'"' => Ok('"'), b'\\' => Ok('\\'), b'/' => Ok('/'), b'b' => Ok('\u{0008}'),
            b'f' => Ok('\u{000C}'), b'n' => Ok('\n'), b'r' => Ok('\r'), b't' => Ok('\t'),
            b'u' => {
                let hi = self.parse_hex4()?;
                let cp = if (0xD800..=0xDBFF).contains(&hi) {
                    if self.bytes.get(self.pos..).is_none_or(|r| !r.starts_with(b"\\u")) {
                        return Err(self.err("unpaired high surrogate"));
                    }
                    self.pos += 2;
                    let lo = self.parse_hex4()?;
                    if !(0xDC00..=0xDFFF).contains(&lo) { return Err(self.err("invalid low surrogate")); }
                    0x1_0000 + (((u32::from(hi) - 0xD800) << 10) | (u32::from(lo) - 0xDC00))
                } else { u32::from(hi) };
                char::from_u32(cp).ok_or_else(|| self.err("invalid unicode escape"))
            }
            _ => Err(self.err("invalid escape")),
        }
    }
    fn parse_hex4(&mut self) -> Res<u16> {
        let s = self.pos.checked_add(4).and_then(|e| self.src.get(self.pos..e))
            .filter(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| self.err("invalid unicode escape"))?;
        self.pos += 4;
        u16::from_str_radix(s, 16).map_err(|_| self.err("invalid unicode escape"))
    }
    fn skip_digits(&mut self) -> usize {
        let start = self.pos;
        while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) { self.pos += 1; }
        self.pos - start
    }
    fn skip_value(&mut self, depth: usize) -> Res {
        if depth >= MAX_JSON_DEPTH { return Err(self.err("nesting too deep")); }
        match self.peek() {
            Some(b'"') => { self.parse_string()?; Ok(()) }
            Some(b'-' | b'0'..=b'9') => {
                self.eat(b'-');
                if !self.eat(b'0') && self.skip_digits() == 0 { return Err(self.err("expected number")); }
                if self.eat(b'.') && self.skip_digits() == 0 { return Err(self.err("expected fraction digit")); }
                if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
                    self.pos += 1;
                    if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) { self.pos += 1; }
                    if self.skip_digits() == 0 { return Err(self.err("expected exponent digit")); }
                }
                Ok(())
            }
            Some(b't' | b'f' | b'n') => {
                let lit: &[u8] = match self.bytes[self.pos] { b't' => b"true", b'f' => b"false", _ => b"null" };
                if self.bytes[self.pos..].starts_with(lit) { self.pos += lit.len(); Ok(()) }
                else { Err(self.err("invalid literal")) }
            }
            Some(b'{') => self.parse_object(|s, _| s.skip_value(depth + 1)),
            Some(b'[') => self.parse_seq(b'[', b']', |s| s.skip_value(depth + 1)),
            _ => Err(self.err("unexpected token")),
        }
    }
}
