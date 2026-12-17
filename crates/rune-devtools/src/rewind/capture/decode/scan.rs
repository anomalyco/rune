//! Zero-DOM RFC 8259 streaming JSON cursor for bounded `.runecap` decoding.
//!
//! Parses typed `.runecap` v1 payloads directly from validated UTF-8 bytes without materializing
//! a `rune_json::Value` tree, enforces a strict container nesting depth cap, and skips unknown
//! keys with zero heap allocations.

use std::borrow::Cow;

/// Maximum JSON container (`{}` / `[]`) nesting depth accepted while decoding or skipping values.
#[doc(hidden)] pub const MAX_JSON_DEPTH: usize = 64;

/// Maximum decoded byte length buffered for an escaped object key; longer escaped keys are still
/// syntax-checked and treated as unknown keys without allocating unbounded memory.
const MAX_ESCAPED_KEY_BYTES: usize = 128;

/// A positioned syntax error, outlined so the parser's hot loops carry only a call.
#[cold]
#[inline(never)]
fn at_byte(what: &str, pos: usize) -> String {
    format!("{what} at byte {pos}")
}

/// [`JsonCursor::expect_byte`]'s miss, outlined off the per-token path.
#[cold]
#[inline(never)]
fn expected_byte(expected: u8, ctx: &str, pos: usize) -> String {
    format!("expected '{}' in {ctx} at byte {pos}", expected as char)
}

/// An invalid-UTF-8 error for `what`, outlined off the string and number scanners.
#[cold]
#[inline(never)]
fn bad_utf8(what: &str, e: std::str::Utf8Error) -> String {
    format!("invalid UTF-8 in {what}: {e}")
}

/// Streaming RFC 8259 JSON parser over a validated UTF-8 byte slice.
#[doc(hidden)] pub struct JsonCursor<'a> {
    src: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> JsonCursor<'a> {
    #[doc(hidden)] pub fn new(bytes: &'a [u8]) -> Result<Self, String> {
        std::str::from_utf8(bytes).map_err(|e| bad_utf8("JSON payload", e))?;
        Ok(Self {
            src: bytes,
            pos: 0,
            depth: 0,
        })
    }

    #[inline]
    fn skip_ws(&mut self) {
        while let Some(&b) = self.src.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    #[inline]
    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.src.get(self.pos).copied()
    }

    fn expect_byte(&mut self, expected: u8, ctx: &str) -> Result<(), String> {
        match self.peek() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            _ => Err(expected_byte(expected, ctx, self.pos)),
        }
    }

    #[inline]
    fn enter_container(&mut self) -> Result<(), String> {
        if self.depth >= MAX_JSON_DEPTH {
            return Err(format!(
                "JSON nesting depth exceeds limit {MAX_JSON_DEPTH}"
            ));
        }
        self.depth += 1;
        Ok(())
    }

    #[inline]
    fn leave_container(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    #[doc(hidden)] pub fn finish(&mut self) -> Result<(), String> {
        self.skip_ws();
        if self.pos != self.src.len() {
            return Err(at_byte("trailing characters after JSON payload", self.pos));
        }
        Ok(())
    }

    /// Consumes `null` and returns `Ok(true)`, or leaves the cursor unchanged and returns `Ok(false)`.
    #[doc(hidden)] pub fn parse_null(&mut self) -> Result<bool, String> {
        if self.peek() != Some(b'n') {
            return Ok(false);
        }
        if self.src.get(self.pos..).is_some_and(|r| r.starts_with(b"null")) {
            self.pos += 4;
            Ok(true)
        } else {
            Err(at_byte("invalid literal", self.pos))
        }
    }

    #[doc(hidden)] pub fn parse_bool(&mut self) -> Result<bool, String> {
        match self.peek() {
            Some(b't') if self.src.get(self.pos..).is_some_and(|r| r.starts_with(b"true")) => {
                self.pos += 4;
                Ok(true)
            }
            Some(b'f') if self.src.get(self.pos..).is_some_and(|r| r.starts_with(b"false")) => {
                self.pos += 5;
                Ok(false)
            }
            _ => Err(at_byte("expected boolean", self.pos)),
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        let end = self
            .pos
            .checked_add(4)
            .ok_or_else(|| "truncated \\u escape in JSON string".to_owned())?;
        let bytes = self
            .src
            .get(self.pos..end)
            .ok_or_else(|| "truncated \\u escape in JSON string".to_owned())?;
        let mut val = 0u16;
        for &b in bytes {
            let d = match b {
                b'0'..=b'9' => u16::from(b - b'0'),
                b'a'..=b'f' => u16::from(b - b'a' + 10),
                b'A'..=b'F' => u16::from(b - b'A' + 10),
                _ => return Err(at_byte("invalid hex digit in \\u escape", self.pos)),
            };
            val = (val << 4) | d;
        }
        self.pos = end;
        Ok(val)
    }

    fn parse_escape(&mut self) -> Result<char, String> {
        let esc = *self
            .src
            .get(self.pos)
            .ok_or_else(|| "unterminated JSON string escape".to_owned())?;
        self.pos += 1;
        match esc {
            b'"' => Ok('"'),
            b'\\' => Ok('\\'),
            b'/' => Ok('/'),
            b'b' => Ok('\u{0008}'),
            b'f' => Ok('\u{000C}'),
            b'n' => Ok('\n'),
            b'r' => Ok('\r'),
            b't' => Ok('\t'),
            b'u' => {
                let hi = self.parse_hex4()?;
                if (0xD800..=0xDBFF).contains(&hi) {
                    if !self.src.get(self.pos..).is_some_and(|r| r.starts_with(b"\\u")) {
                        return Err("unpaired high UTF-16 surrogate in JSON string".to_owned());
                    }
                    self.pos += 2;
                    let lo = self.parse_hex4()?;
                    if !(0xDC00..=0xDFFF).contains(&lo) {
                        return Err("invalid low UTF-16 surrogate in JSON string".to_owned());
                    }
                    let cp = 0x10000
                        + (((u32::from(hi) - 0xD800) << 10) | (u32::from(lo) - 0xDC00));
                    char::from_u32(cp)
                        .ok_or_else(|| "invalid Unicode scalar in JSON string".to_owned())
                } else if (0xDC00..=0xDFFF).contains(&hi) {
                    Err("unpaired low UTF-16 surrogate in JSON string".to_owned())
                } else {
                    char::from_u32(u32::from(hi))
                        .ok_or_else(|| "invalid Unicode scalar in JSON string".to_owned())
                }
            }
            _ => Err(at_byte("invalid JSON string escape", self.pos)),
        }
    }

    fn parse_string_cow(&mut self, max_escaped_len: Option<usize>) -> Result<Option<Cow<'a, str>>, String> {
        self.expect_byte(b'"', "string")?;
        let src = self.src;
        let start = self.pos;
        while let Some(&b) = src.get(self.pos) {
            if b == b'"' {
                let s = std::str::from_utf8(&src[start..self.pos])
                    .map_err(|e| bad_utf8("JSON string", e))?;
                self.pos += 1;
                return Ok(Some(Cow::Borrowed(s)));
            }
            if b == b'\\' {
                let prefix = std::str::from_utf8(&src[start..self.pos])
                    .map_err(|e| bad_utf8("JSON string", e))?;
                let mut overflowed = max_escaped_len.is_some_and(|lim| prefix.len() > lim);
                let mut out = if overflowed {
                    String::new()
                } else {
                    let mut buf = String::with_capacity(prefix.len().saturating_add(16));
                    buf.push_str(prefix);
                    buf
                };
                loop {
                    let cur = *src
                        .get(self.pos)
                        .ok_or_else(|| "unterminated JSON string".to_owned())?;
                    if cur == b'"' {
                        self.pos += 1;
                        return Ok((!overflowed).then_some(Cow::Owned(out)));
                    }
                    if cur == b'\\' {
                        self.pos += 1;
                        let ch = self.parse_escape()?;
                        if !overflowed {
                            if max_escaped_len
                                .is_some_and(|lim| out.len() + ch.len_utf8() > lim)
                            {
                                overflowed = true;
                            } else {
                                out.push(ch);
                            }
                        }
                        continue;
                    }
                    let chunk_start = self.pos;
                    while let Some(&c) = src.get(self.pos) {
                        if c == b'"' || c == b'\\' {
                            break;
                        }
                        if c < 0x20 {
                            return Err("unescaped control character in JSON string".to_owned());
                        }
                        self.pos += 1;
                    }
                    if !overflowed {
                        let chunk = std::str::from_utf8(&src[chunk_start..self.pos])
                            .map_err(|e| bad_utf8("JSON string", e))?;
                        if max_escaped_len.is_some_and(|lim| out.len() + chunk.len() > lim) {
                            overflowed = true;
                        } else {
                            out.push_str(chunk);
                        }
                    }
                }
            }
            if b < 0x20 {
                return Err("unescaped control character in JSON string".to_owned());
            }
            self.pos += 1;
        }
        Err("unterminated JSON string".to_owned())
    }

    fn skip_string(&mut self) -> Result<(), String> {
        self.expect_byte(b'"', "string")?;
        while let Some(&b) = self.src.get(self.pos) {
            if b == b'"' {
                self.pos += 1;
                return Ok(());
            }
            if b == b'\\' {
                self.pos += 1;
                self.parse_escape()?;
                continue;
            }
            if b < 0x20 {
                return Err("unescaped control character in JSON string".to_owned());
            }
            self.pos += 1;
        }
        Err("unterminated JSON string".to_owned())
    }

    #[doc(hidden)] pub fn parse_str_cow(&mut self) -> Result<Cow<'a, str>, String> {
        self.parse_string_cow(None)?
            .ok_or_else(|| "expected JSON string".to_owned())
    }

    #[doc(hidden)] pub fn parse_string(&mut self) -> Result<String, String> {
        Ok(self.parse_str_cow()?.into_owned())
    }

    #[doc(hidden)] pub fn parse_opt_string(&mut self) -> Result<Option<String>, String> {
        if self.parse_null()? {
            return Ok(None);
        }
        Ok(Some(self.parse_string()?))
    }

    fn scan_number_slice(&mut self) -> Result<&'a str, String> {
        self.skip_ws();
        let src = self.src;
        let start = self.pos;
        if src.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        match src.get(self.pos) {
            Some(b'0') => {
                self.pos += 1;
                if matches!(src.get(self.pos), Some(b'0'..=b'9')) {
                    return Err(at_byte("leading zero in JSON number", start));
                }
            }
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(src.get(self.pos), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(at_byte("expected JSON number", start)),
        }
        if src.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            if !matches!(src.get(self.pos), Some(b'0'..=b'9')) {
                return Err(at_byte("invalid fraction in JSON number", start));
            }
            while matches!(src.get(self.pos), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(src.get(self.pos), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(src.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(src.get(self.pos), Some(b'0'..=b'9')) {
                return Err(at_byte("invalid exponent in JSON number", start));
            }
            while matches!(src.get(self.pos), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        std::str::from_utf8(&src[start..self.pos])
            .map_err(|e| bad_utf8("JSON number", e))
    }

    #[doc(hidden)] pub fn parse_u64(&mut self) -> Result<u64, String> {
        let s = self.scan_number_slice()?;
        s.parse::<u64>()
            .map_err(|_| format!("expected unsigned integer, got {s:?}"))
    }

    #[doc(hidden)] pub fn parse_u32(&mut self) -> Result<u32, String> {
        let v = self.parse_u64()?;
        u32::try_from(v).map_err(|_| format!("integer {v} overflows u32"))
    }

    #[doc(hidden)] pub fn parse_i64(&mut self) -> Result<i64, String> {
        let s = self.scan_number_slice()?;
        s.parse::<i64>()
            .map_err(|_| format!("expected signed integer, got {s:?}"))
    }

    #[doc(hidden)] pub fn parse_i32(&mut self) -> Result<i32, String> {
        let v = self.parse_i64()?;
        i32::try_from(v).map_err(|_| format!("integer {v} overflows i32"))
    }

    #[doc(hidden)] pub fn parse_f64(&mut self) -> Result<f64, String> {
        let s = self.scan_number_slice()?;
        let v = s
            .parse::<f64>()
            .map_err(|_| format!("expected finite number, got {s:?}"))?;
        if !v.is_finite() {
            return Err(format!("non-finite number {s:?}"));
        }
        Ok(v)
    }

    #[doc(hidden)] pub fn parse_f32(&mut self) -> Result<f32, String> {
        let v = self.parse_f64()?;
        let f = v as f32;
        if !f.is_finite() {
            return Err(format!("number {v} overflows finite f32"));
        }
        Ok(f)
    }

    #[doc(hidden)] pub fn parse_object<F>(&mut self, ctx: &str, mut on_entry: F) -> Result<(), String>
    where
        F: FnMut(&mut Self, &str) -> Result<(), String>,
    {
        self.expect_byte(b'{', ctx)?;
        self.enter_container()?;
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.leave_container();
            return Ok(());
        }
        loop {
            let key = self.parse_string_cow(Some(MAX_ESCAPED_KEY_BYTES))?;
            self.expect_byte(b':', ctx)?;
            match key.as_deref() {
                Some(k) => on_entry(self, k)?,
                None => self.skip_value()?,
            }
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(format!("expected ',' or '}}' in {ctx}")),
            }
        }
        self.leave_container();
        Ok(())
    }

    #[doc(hidden)] pub fn parse_array_bounded<F>(
        &mut self,
        ctx: &str,
        max: usize,
        mut on_item: F,
    ) -> Result<usize, String>
    where
        F: FnMut(&mut Self, usize) -> Result<(), String>,
    {
        self.expect_byte(b'[', ctx)?;
        self.enter_container()?;
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.leave_container();
            return Ok(0);
        }
        let mut count = 0usize;
        loop {
            if count >= max {
                return Err(format!("{ctx} length exceeds limit {max}"));
            }
            on_item(self, count)?;
            count += 1;
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(format!("expected ',' or ']' in {ctx}")),
            }
        }
        self.leave_container();
        Ok(count)
    }

    /// Skips any valid JSON value with zero heap allocations while enforcing [`MAX_JSON_DEPTH`].
    #[doc(hidden)] pub fn skip_value(&mut self) -> Result<(), String> {
        match self.peek() {
            Some(b'"') => self.skip_string(),
            Some(b'{') => {
                self.pos += 1;
                self.enter_container()?;
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    self.leave_container();
                    return Ok(());
                }
                loop {
                    self.skip_string()?;
                    self.expect_byte(b':', "skipped object")?;
                    self.skip_value()?;
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            break;
                        }
                        _ => return Err("expected ',' or '}' in skipped object".to_owned()),
                    }
                }
                self.leave_container();
                Ok(())
            }
            Some(b'[') => {
                self.pos += 1;
                self.enter_container()?;
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    self.leave_container();
                    return Ok(());
                }
                loop {
                    self.skip_value()?;
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            break;
                        }
                        _ => return Err("expected ',' or ']' in skipped array".to_owned()),
                    }
                }
                self.leave_container();
                Ok(())
            }
            Some(b't' | b'f') => self.parse_bool().map(|_| ()),
            Some(b'n') => {
                if self.parse_null()? {
                    Ok(())
                } else {
                    Err(at_byte("invalid literal", self.pos))
                }
            }
            Some(b'-' | b'0'..=b'9') => self.scan_number_slice().map(|_| ()),
            _ => Err(at_byte("unexpected token in JSON", self.pos)),
        }
    }
}

/// The non-generic error body every `ensure_unset` / `set_once` instantiation shares.
#[cold]
#[inline(never)]
fn duplicate_field(field: &str) -> String {
    format!("duplicate field {field:?}")
}

/// The non-generic error body every `req` instantiation shares.
#[cold]
#[inline(never)]
fn missing_field(field: &str) -> String {
    format!("missing field {field:?}")
}

#[doc(hidden)] pub fn ensure_unset<T>(slot: &Option<T>, field: &str) -> Result<(), String> {
    if slot.is_some() {
        return Err(duplicate_field(field));
    }
    Ok(())
}

#[doc(hidden)] pub fn set_once<T>(slot: &mut Option<T>, val: T, field: &str) -> Result<(), String> {
    if slot.is_some() {
        return Err(duplicate_field(field));
    }
    *slot = Some(val);
    Ok(())
}

#[doc(hidden)] pub fn req<T>(slot: Option<T>, field: &str) -> Result<T, String> {
    slot.ok_or_else(|| missing_field(field))
}
