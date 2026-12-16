/// Strips one pair of surrounding `"…"` quotes (unescaping `\"`), then runs [`clean`].
pub(crate) fn clean_quoted(s: &str) -> String {
    let t = s.trim();
    if let Some(inner) = t.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        return clean(&inner.replace("\\\"", "\""));
    }
    clean(t)
}

/// The first word of a statement, split at whitespace or `:` (`subgraph` in
/// `subgraph one[One]`).
pub(crate) fn keyword(s: &str) -> &str {
    s.split(|c: char| c.is_whitespace() || c == ':').next().unwrap_or("")
}

/// A `title` statement's text, cleaned; `None` when it says nothing.
pub(crate) fn parse_title_rest(s: &str) -> Option<String> {
    let t = clean_quoted(s["title".len()..].trim());
    (!t.is_empty()).then_some(t)
}

/// Mermaid label markup to plain text: `<br>` and `\n` breaks, entity codes, markdown-string backticks.
pub(crate) fn clean(s: &str) -> String {
    let s = s.trim();
    // A markdown string's wrapping pair; backticks inside it mark code ([`crate::canvas::code`]).
    let s = s.strip_prefix('`').and_then(|s| s.strip_suffix('`')).filter(|s| !s.contains('`')).unwrap_or(s);
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(['<', '#', '&', '\\']) {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let bytes = rest.as_bytes();
        let (rep, len) = if bytes.get(..4).is_some_and(|b| b.eq_ignore_ascii_case(b"<br>")) {
            ("\n", 4)
        } else if bytes.get(..5).is_some_and(|b| b.eq_ignore_ascii_case(b"<br/>")) {
            ("\n", 5)
        } else if bytes.get(..6).is_some_and(|b| b.eq_ignore_ascii_case(b"<br />")) {
            ("\n", 6)
        } else if rest.starts_with("\\n") {
            ("\n", 2)
        } else if rest.starts_with("#quot;") {
            ("\"", 6)
        } else if rest.starts_with("#59;") {
            (";", 4)
        } else if rest.starts_with("#35;") {
            ("#", 4)
        } else if rest.starts_with("&amp;") {
            ("&", 5)
        } else if rest.starts_with("&lt;") {
            ("<", 4)
        } else if rest.starts_with("&gt;") {
            (">", 4)
        } else if rest.starts_with("&quot;") {
            ("\"", 6)
        } else if rest.starts_with("&apos;") || rest.starts_with("#apos;") {
            ("'", 6)
        } else {
            (&rest[..1], 1)
        };
        out.push_str(rep);
        rest = &rest[len..];
    }
    out.push_str(rest);
    let mut trimmed = String::with_capacity(out.len());
    for (i, line) in out.lines().enumerate() {
        if i > 0 {
            trimmed.push('\n');
        }
        trimmed.push_str(line.trim());
    }
    trimmed
}

/// What follows keyword `w` and a space, trimmed.
pub(crate) fn word<'a>(l: &'a str, w: &str) -> Option<&'a str> {
    l.strip_prefix(w).filter(|r| r.is_empty() || r.starts_with(char::is_whitespace)).map(str::trim)
}

/// A line split at `;` outside quotes and brackets (and never at an HTML entity's `;`).
pub(crate) fn statements(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut quoted, mut escaped, mut brackets) = (0usize, false, false, 0usize);
    for (i, c) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if quoted {
            match c {
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => quoted = true,
            '[' | '(' | '{' => brackets += 1,
            ']' | ')' | '}' => brackets = brackets.saturating_sub(1),
            ';' if brackets == 0 && !ends_with_entity(&line[start..i]) => {
                out.push(&line[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&line[start..]);
    out.into_iter().map(str::trim).filter(|s| !s.is_empty() && !s.starts_with("%%")).collect()
}

/// Whether `before_semi` ends with a Mermaid or HTML entity head (the part before `;`), such as
/// `&amp`, `#quot`, or a 1–6 digit `#59` numeric reference.
///
/// Numeric `#digits` tails are excluded inside `style`, `classDef`, and `linkStyle` directives and
/// after CSS colour properties (for 3-, 4-, or 6-digit hex values) so `fill:#333;` still ends its
/// statement.
fn ends_with_entity(before_semi: &str) -> bool {
    const NAMED: &[&[u8]] = &[b"&amp", b"&lt", b"&gt", b"&quot", b"&apos", b"#quot", b"#apos"];
    let bytes = before_semi.as_bytes();
    if NAMED.iter().any(|ent| {
        bytes
            .len()
            .checked_sub(ent.len())
            .and_then(|at| bytes.get(at..))
            .is_some_and(|tail| tail.eq_ignore_ascii_case(ent))
    }) {
        return true;
    }
    if is_style_directive(before_semi) {
        return false;
    }
    let digits = bytes.iter().rev().take_while(|b| b.is_ascii_digit()).count();
    if !(1..=6).contains(&digits) {
        return false;
    }
    let Some(hash) = bytes.len().checked_sub(digits + 1) else {
        return false;
    };
    if bytes[hash] != b'#' {
        return false;
    }
    !(matches!(digits, 3 | 4 | 6) && after_css_color_prop(&before_semi[..hash]))
}

/// Whether `frag` starts with a Mermaid CSS directive (`style`, `classDef`, or `linkStyle`)
/// followed by whitespace (ASCII case-insensitive).
fn is_style_directive(frag: &str) -> bool {
    const DIRECTIVES: &[&[u8]] = &[b"style", b"classdef", b"linkstyle"];
    let trimmed = frag.trim_start();
    let bytes = trimmed.as_bytes();
    DIRECTIVES.iter().any(|kw| {
        bytes.get(..kw.len()).is_some_and(|head| head.eq_ignore_ascii_case(kw))
            && trimmed[kw.len()..].starts_with(char::is_whitespace)
    })
}

/// Whether `before_hash` immediately follows a CSS colour property (`fill:`, `stroke:`, `color:`,
/// `background:`, or `background-color:`), allowing whitespace around `:`.
fn after_css_color_prop(before_hash: &str) -> bool {
    const PROPS: &[&[u8]] = &[b"fill", b"stroke", b"color", b"background", b"background-color"];
    let Some(before_colon) = before_hash.trim_end().strip_suffix(':') else {
        return false;
    };
    let name = before_colon.trim_end();
    let bytes = name.as_bytes();
    PROPS.iter().any(|prop| {
        let Some(at) = bytes.len().checked_sub(prop.len()) else {
            return false;
        };
        bytes[at..].eq_ignore_ascii_case(prop)
            && name[..at].chars().next_back().is_none_or(|c| !c.is_alphanumeric() && c != '_' && c != '-')
    })
}

/// A byte cursor over one statement.
pub(crate) struct Cur<'a> {
    pub s: &'a str,
    pub i: usize,
}

impl<'a> Cur<'a> {
    pub fn new(s: &'a str) -> Self {
        Cur { s, i: 0 }
    }
    pub fn rest(&self) -> &'a str {
        &self.s[self.i..]
    }
    pub fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }
    pub fn peek2(&self) -> Option<char> {
        self.rest().chars().nth(1)
    }
    pub fn bump(&mut self) {
        if let Some(c) = self.peek() {
            self.i += c.len_utf8();
        }
    }
    pub fn eat(&mut self, t: &str) -> bool {
        let hit = self.rest().starts_with(t);
        if hit {
            self.i += t.len();
        }
        hit
    }
    pub fn skip_ws(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.bump();
        }
    }
    pub fn done(&self) -> bool {
        self.i >= self.s.len()
    }
}
