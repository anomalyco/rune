//! Focus-scoped [`KeyContext`] annotations and boolean [`KeyPredicate`] expressions.

use std::fmt;
use std::str::FromStr;

use super::KeymapError;

const MAX_PREDICATE_DEPTH: usize = 64;

/// Structured tags and key-value pairs attached to an [`El`](crate::El) along the focus path.
///
/// Ancestor and descendant contexts compose innermost-first:
/// - Tags accumulate along the chain unless a descendant explicitly unsets a tag with
///   [`KeyContext::with_unset_tag`] or [`El::unset_key_context`](crate::El::unset_key_context).
/// - Key-value entries shadow ancestor entries that share the same key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct KeyContext {
    tags: Vec<(String, bool)>,
    values: Vec<(String, String)>,
}

impl KeyContext {
    /// An empty key context with no tags or key-value entries.
    #[inline]
    pub const fn new() -> Self {
        Self { tags: Vec::new(), values: Vec::new() }
    }

    /// Returns `true` when this context defines no tags (including unsets) and no key-value entries.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.tags.is_empty() && self.values.is_empty()
    }

    /// Builder that sets boolean tag `tag` to present (`true`). Empty or whitespace-only tags
    /// are ignored.
    pub fn with_tag(mut self, tag: impl Into<String>) -> Self {
        self.insert_tag(tag);
        self
    }

    /// Sets boolean tag `tag` to present (`true`) in place. Empty or whitespace-only tags are
    /// ignored.
    #[inline]
    pub fn insert_tag(&mut self, tag: impl Into<String>) -> &mut Self {
        self.set_tag_owned(tag.into(), true)
    }

    /// Builder that explicitly shadows `tag` to absent (`false`) so an inherited ancestor tag
    /// does not match inside this subtree.
    pub fn with_unset_tag(mut self, tag: impl Into<String>) -> Self {
        self.unset_tag(tag);
        self
    }

    /// Explicitly shadows `tag` to absent (`false`) in place.
    #[inline]
    pub fn unset_tag(&mut self, tag: impl Into<String>) -> &mut Self {
        self.set_tag_owned(tag.into(), false)
    }

    /// Non-generic body of [`insert_tag`](Self::insert_tag) and [`unset_tag`](Self::unset_tag):
    /// sets `tag` (trimmed; empty or whitespace-only is ignored) to `present`.
    fn set_tag_owned(&mut self, tag: String, present: bool) -> &mut Self {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            return self;
        }
        let name = if trimmed.len() == tag.len() { tag } else { trimmed.to_owned() };
        if let Some((_, slot)) = self.tags.iter_mut().find(|(t, _)| *t == name) {
            *slot = present;
        } else {
            self.tags.push((name, present));
        }
        self
    }

    /// Builder that sets `key = value`, shadowing any ancestor value for `key`. Empty keys are
    /// ignored.
    pub fn with_kv(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.insert_kv(key, value);
        self
    }

    /// Sets `key = value` in place, updating an existing entry for `key` if present.
    #[inline]
    pub fn insert_kv(&mut self, key: impl Into<String>, value: impl Into<String>) -> &mut Self {
        self.insert_kv_owned(key.into(), value.into())
    }

    /// Non-generic body of [`insert_kv`](Self::insert_kv).
    fn insert_kv_owned(&mut self, key: String, value: String) -> &mut Self {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            return self;
        }
        let name = if trimmed.len() == key.len() { key } else { trimmed.to_owned() };
        if let Some((_, existing)) = self.values.iter_mut().find(|(k, _)| *k == name) {
            *existing = value;
        } else {
            self.values.push((name, value));
        }
        self
    }

    /// Merges `other` onto `self`, with `other`'s tags, unsets, and key-value entries winning on
    /// conflict.
    pub fn merge_from(&mut self, other: &Self) {
        for (tag, present) in &other.tags {
            if *present {
                self.insert_tag(tag.clone());
            } else {
                self.unset_tag(tag.clone());
            }
        }
        for (key, value) in &other.values {
            self.insert_kv(key.clone(), value.clone());
        }
    }

    /// Merges a chain of contexts ordered **innermost-to-root** into a single resolved context
    /// where inner entries shadow outer ones.
    pub fn resolve<'a>(innermost_to_root: impl IntoIterator<Item = &'a Self>) -> Self {
        let mut resolved = Self::new();
        for ctx in innermost_to_root {
            for (tag, present) in &ctx.tags {
                if !resolved.tags.iter().any(|(t, _)| t == tag) {
                    resolved.tags.push((tag.clone(), *present));
                }
            }
            for (key, value) in &ctx.values {
                if !resolved.values.iter().any(|(k, _)| k == key) {
                    resolved.values.push((key.clone(), value.clone()));
                }
            }
        }
        // Drop explicit `false` markers once merged so resolved equality compares observable state.
        resolved.tags.retain(|(_, present)| *present);
        resolved
    }

    /// Whether boolean tag `tag` is active in this context.
    #[inline]
    pub fn has_tag(&self, tag: &str) -> bool {
        self.tags.iter().find(|(t, _)| t == tag).is_some_and(|(_, present)| *present)
    }

    /// The string value associated with `key`, if set.
    #[inline]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    /// Whether `name` is explicitly defined (as a tag/unset or key-value entry) on this single
    /// context layer.
    #[inline]
    #[doc(hidden)] pub fn defines(&self, name: &str) -> bool {
        self.tags.iter().any(|(t, _)| t == name) || self.values.iter().any(|(k, _)| k == name)
    }

    /// Evaluates whether `name` is truthy for a bare identifier predicate: active tag, or a
    /// key-value entry whose value is neither empty nor `"false"`.
    #[inline]
    fn is_truthy(&self, name: &str) -> bool {
        if let Some((_, present)) = self.tags.iter().find(|(t, _)| t == name) {
            return *present;
        }
        self.get(name).is_some_and(|v| !v.is_empty() && v != "false")
    }

    /// Returns whether this context satisfies `predicate`.
    #[inline]
    pub fn matches(&self, predicate: &KeyPredicate) -> bool {
        predicate.matches(self)
    }

    /// Active tags defined on this context (excluding explicit unset markers).
    pub fn tags(&self) -> impl Iterator<Item = &str> {
        self.tags.iter().filter_map(|(t, present)| present.then_some(t.as_str()))
    }

    /// Key-value entries defined on this context.
    pub fn values(&self) -> &[(String, String)] {
        &self.values
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Expr {
    Bool(bool),
    Ident(String),
    Eq(String, String),
    NotEq(String, String),
    Not(Box<Expr>),
    And(Vec<Expr>),
    Or(Vec<Expr>),
}

impl Expr {
    fn eval(&self, ctx: &KeyContext) -> bool {
        match self {
            Self::Bool(b) => *b,
            Self::Ident(name) => ctx.is_truthy(name),
            Self::Eq(key, val) => ctx.get(key) == Some(val.as_str()),
            Self::NotEq(key, val) => ctx.get(key) != Some(val.as_str()),
            Self::Not(inner) => !inner.eval(ctx),
            Self::And(items) => items.iter().all(|e| e.eval(ctx)),
            Self::Or(items) => items.iter().any(|e| e.eval(ctx)),
        }
    }

    fn specificity(&self) -> usize {
        match self {
            Self::Bool(_) => 0,
            Self::Ident(_) | Self::Eq(_, _) | Self::NotEq(_, _) => 1,
            Self::Not(inner) => inner.specificity(),
            Self::And(items) | Self::Or(items) => items.iter().map(Self::specificity).sum(),
        }
    }

    fn visit_names(&self, f: &mut impl FnMut(&str)) {
        match self {
            Self::Bool(_) => {}
            Self::Ident(name) | Self::Eq(name, _) | Self::NotEq(name, _) => f(name),
            Self::Not(inner) => inner.visit_names(f),
            Self::And(items) | Self::Or(items) => {
                for item in items {
                    item.visit_names(f);
                }
            }
        }
    }

    fn fmt_prec(&self, f: &mut fmt::Formatter<'_>, parent_prec: u8) -> fmt::Result {
        match self {
            Self::Bool(b) => write!(f, "{b}"),
            Self::Ident(name) => f.write_str(name),
            Self::Eq(key, val) => {
                f.write_str(key)?;
                f.write_str(" == ")?;
                fmt_value(f, val)
            }
            Self::NotEq(key, val) => {
                f.write_str(key)?;
                f.write_str(" != ")?;
                fmt_value(f, val)
            }
            Self::Not(inner) => {
                f.write_str("!")?;
                inner.fmt_prec(f, 3)
            }
            Self::And(items) => {
                if parent_prec > 2 { f.write_str("(")?; }
                for (i, item) in items.iter().enumerate() {
                    if i > 0 { f.write_str(" && ")?; }
                    item.fmt_prec(f, 2)?;
                }
                if parent_prec > 2 { f.write_str(")")?; }
                Ok(())
            }
            Self::Or(items) => {
                if parent_prec > 1 { f.write_str("(")?; }
                for (i, item) in items.iter().enumerate() {
                    if i > 0 { f.write_str(" || ")?; }
                    item.fmt_prec(f, 1)?;
                }
                if parent_prec > 1 { f.write_str(")")?; }
                Ok(())
            }
        }
    }
}

fn fmt_value(f: &mut fmt::Formatter<'_>, val: &str) -> fmt::Result {
    if !val.is_empty() && val.chars().all(is_ident_char) {
        f.write_str(val)
    } else {
        f.write_str("\"")?;
        for c in val.chars() {
            match c {
                '\\' => f.write_str("\\\\")?,
                '"' => f.write_str("\\\"")?,
                c => fmt::Write::write_char(f, c)?,
            }
        }
        f.write_str("\"")
    }
}

/// A compiled boolean expression matched against a resolved [`KeyContext`].
///
/// Supported syntax (from lowest to highest precedence):
/// - `a || b` (logical OR)
/// - `a && b` (logical AND)
/// - `!a` (logical NOT)
/// - `(a)` (grouping)
/// - `tag` (active tag or truthy key-value entry), `true`, `false`
/// - `key == value`, `key != value` (bare token or single/double-quoted string)
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeyPredicate {
    expr: Expr,
}

/// Panics, at the app's line, on a predicate literal that doesn't parse; outlined off
/// [`KeyPredicate::new`].
#[cold]
#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn bad_literal(e: &KeymapError) -> ! {
    panic!("{e}")
}

impl KeyPredicate {
    /// Parses a predicate literal, panicking on syntax errors. For user-edited configuration
    /// files, use [`Self::parse`] or [`str::parse`].
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn new(expr: &str) -> Self {
        // A `match`, not `unwrap_or_else`: a closure would drop `#[track_caller]` and report
        // this line instead of the caller's.
        match Self::parse(expr) {
            Ok(predicate) => predicate,
            Err(e) => bad_literal(&e),
        }
    }

    /// Parses a predicate expression string.
    pub fn parse(expr: &str) -> Result<Self, KeymapError> {
        expr.parse()
    }

    /// Evaluates this predicate against `context`.
    #[inline]
    pub fn matches(&self, context: &KeyContext) -> bool {
        self.expr.eval(context)
    }

    /// Number of leaf predicate terms (`tag`, `key == value`, `key != value`). Used to break
    /// ties between bindings matched at the same context depth.
    #[inline]
    #[doc(hidden)] pub fn specificity(&self) -> usize {
        self.expr.specificity()
    }

    /// Returns the deepest index in `root_to_leaf` (0 = outermost, `len - 1` = focused) that
    /// explicitly defines any tag or key referenced by this predicate, or `None` if none do.
    #[doc(hidden)] pub fn deepest_setter_depth(&self, root_to_leaf: &[&KeyContext]) -> Option<usize> {
        let mut deepest: Option<usize> = None;
        self.expr.visit_names(&mut |name| {
            if let Some(d) = root_to_leaf.iter().rposition(|ctx| ctx.defines(name)) {
                deepest = Some(deepest.map_or(d, |cur| cur.max(d)));
            }
        });
        deepest
    }
}

impl fmt::Display for KeyPredicate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.expr.fmt_prec(f, 0)
    }
}

impl FromStr for KeyPredicate {
    type Err = KeymapError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let mut parser = Parser { src: input, pos: 0, depth: 0 };
        let expr = parser.parse_or()?;
        parser.skip_ws();
        if parser.pos < parser.src.len() {
            return Err(KeymapError::predicate(input, "unexpected trailing tokens"));
        }
        Ok(Self { expr })
    }
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.rest().chars().next() {
            if c.is_whitespace() {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
    }

    fn eat(&mut self, tok: &str) -> bool {
        self.skip_ws();
        if self.rest().starts_with(tok) {
            self.pos += tok.len();
            true
        } else {
            false
        }
    }

    fn parse_or(&mut self) -> Result<Expr, KeymapError> {
        let first = self.parse_and()?;
        if !self.eat("||") {
            return Ok(first);
        }
        let mut items = vec![first, self.parse_and()?];
        while self.eat("||") {
            items.push(self.parse_and()?);
        }
        Ok(Expr::Or(items))
    }

    fn parse_and(&mut self) -> Result<Expr, KeymapError> {
        let first = self.parse_unary()?;
        if !self.eat("&&") {
            return Ok(first);
        }
        let mut items = vec![first, self.parse_unary()?];
        while self.eat("&&") {
            items.push(self.parse_unary()?);
        }
        Ok(Expr::And(items))
    }

    fn parse_unary(&mut self) -> Result<Expr, KeymapError> {
        self.skip_ws();
        if self.rest().starts_with('!') && !self.rest().starts_with("!=") {
            self.pos += 1;
            self.enter_depth()?;
            let inner = self.parse_unary();
            self.depth -= 1;
            return Ok(Expr::Not(Box::new(inner?)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Expr, KeymapError> {
        if self.eat("(") {
            self.enter_depth()?;
            let inner = self.parse_or();
            self.depth -= 1;
            let inner = inner?;
            if !self.eat(")") {
                return Err(KeymapError::predicate(self.src, "missing closing ')'"));
            }
            return Ok(inner);
        }
        let ident = self.parse_ident()?;
        if self.eat("==") {
            let val = self.parse_value()?;
            return Ok(Expr::Eq(ident, val));
        }
        if self.eat("!=") {
            let val = self.parse_value()?;
            return Ok(Expr::NotEq(ident, val));
        }
        match ident.as_str() {
            "true" => Ok(Expr::Bool(true)),
            "false" => Ok(Expr::Bool(false)),
            _ => Ok(Expr::Ident(ident)),
        }
    }

    fn enter_depth(&mut self) -> Result<(), KeymapError> {
        self.depth += 1;
        if self.depth > MAX_PREDICATE_DEPTH {
            return Err(KeymapError::predicate(self.src, "predicate nesting too deep"));
        }
        Ok(())
    }

    fn parse_ident(&mut self) -> Result<String, KeymapError> {
        self.skip_ws();
        let start = self.pos;
        while let Some(c) = self.rest().chars().next() {
            if is_ident_char(c) {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(KeymapError::predicate(self.src, "expected identifier"));
        }
        Ok(self.src[start..self.pos].to_owned())
    }

    fn parse_value(&mut self) -> Result<String, KeymapError> {
        self.skip_ws();
        let Some(quote) = self.rest().chars().next() else {
            return Err(KeymapError::predicate(self.src, "expected value"));
        };
        if quote == '"' || quote == '\'' {
            self.pos += 1;
            let mut out = String::new();
            let mut escaped = false;
            for c in self.src[self.pos..].chars() {
                self.pos += c.len_utf8();
                if escaped {
                    out.push(c);
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == quote {
                    return Ok(out);
                } else {
                    out.push(c);
                }
            }
            return Err(KeymapError::predicate(self.src, "unterminated quoted string"));
        }
        self.parse_ident()
    }
}

#[inline]
fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/')
}
