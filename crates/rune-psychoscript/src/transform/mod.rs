//! Zero-config TypeScript type erasure, JSX lowering, and ESM-to-CJS lowering using Oxc.
//!
//! Preserves 1:1 original line numbers across every erased TypeScript span, lowered JSX element,
//! and rewritten ESM import/export statement so runtime stack traces and syntax diagnostics point
//! directly to the author's `.ts` / `.tsx` / `.jsx` / `.js` source lines.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;

use oxc_allocator::Allocator;
use oxc_ast::ast::{Declaration, ExportSpecifier, ImportOrExportKind, StringLiteral};
use oxc_ast_visit::Visit;
use oxc_parser::{ParseOptions, Parser};
use oxc_span::{SourceType, Span};

mod jsx;
mod text;
mod visitor;

use crate::{ErrorKind, ScriptError};
use text::{
    Edit, EditKind, apply_edits, byte_to_line_col, contains_esm_keyword, export_name_str,
    find_export_default_end, find_last_keyword, is_ident_continue, is_ident_start, prop_access,
    skip_ws_and_comments, str_lit, write_js_string_literal,
};

/// Deepest syntactic nesting accepted during TS/JSX/ESM transformation, matching
/// `psychoscript::compiler::MAX_NESTING` so deeply nested chains and expressions fail cleanly
/// with a syntax error instead of overflowing the call stack.
pub(super) const MAX_NESTING: u32 = 2_000;

/// Transforms TypeScript (`.ts`/`.tsx`), JSX (`.jsx`/`.tsx`), and ESM (`import`/`export`)
/// modules into plain CommonJS JS while keeping line numbers identical to the input.
///
/// Plain CommonJS `.js` files with no `import`/`export` tokens bypass parsing completely.
#[cfg(test)]
pub(crate) fn transform<'a>(path: &str, source: &'a str) -> Result<Cow<'a, str>, ScriptError> {
    transform_module(path, source).map(|(code, _)| code)
}

/// Like `transform`, also returning the collision-free module wrapper parameter name bound to the
/// VM's native freeze helper whenever static JSX prop templates were hoisted.
pub(crate) fn transform_module<'a>(
    path: &str,
    source: &'a str,
) -> Result<(Cow<'a, str>, Option<String>), ScriptError> {
    let is_tsx = path.ends_with(".tsx");
    let is_jsx = path.ends_with(".jsx");
    let is_ts = path.ends_with(".ts");
    if !is_ts && !is_tsx && !is_jsx && !contains_esm_keyword(source) {
        return Ok((Cow::Borrowed(source), None));
    }
    let allocator = Allocator::default();
    let st = if is_tsx {
        SourceType::tsx()
    } else if is_jsx {
        SourceType::unambiguous().with_jsx(true)
    } else if is_ts {
        SourceType::ts()
    } else {
        SourceType::unambiguous()
    };
    let ret = Parser::new(&allocator, source, st)
        .with_options(ParseOptions {
            allow_return_outside_function: true,
            enable_ident_hashes: false,
            ..Default::default()
        })
        .parse();
    if let Some(diag) = ret.diagnostics.first() {
        let loc = diag
            .labels
            .first()
            .map(|l| byte_to_line_col(source, l.offset() as usize))
            .map(|(line, col)| format!("{path}:{line}:{col}: "))
            .unwrap_or_else(|| [path, ": "].concat());
        return Err(ScriptError::new(
            ErrorKind::Syntax,
            format!("{loc}{}", diag.message),
        ));
    }
    let mut c = Collector {
        path,
        source,
        edits: Vec::new(),
        arena: String::new(),
        error: None,
        depth: 0,
        next_mod: 0,
        has_esm: false,
        templates: Vec::new(),
        template_ids: HashMap::new(),
        template_prefix: None,
        attr_scratch: jsx::JsxAttrScratch::default(),
    };
    c.visit_program(&ret.program);
    if let Some(err) = c.error {
        return Err(err);
    }
    let mut freeze_param = None;
    if c.has_esm || !c.templates.is_empty() {
        let pos = if c.has_esm {
            0
        } else {
            ret.program
                .directives
                .last()
                .map_or(0, |d| d.span.end as usize)
        };
        let off = c.arena.len();
        if c.has_esm {
            c.arena.push_str("\"use strict\"; ");
        }
        if !c.templates.is_empty() {
            if pos > 0 && source.as_bytes().get(pos - 1) != Some(&b';') {
                c.arena.push(';');
            }
            let freeze = pick_fresh_ident(source, "__rune_freeze");
            let prefix = c.template_prefix.as_deref().unwrap_or("__rune_t");
            for (id, body) in c.templates.iter().enumerate() {
                write!(c.arena, "const {prefix}{id} = {freeze}({body}); ").ok();
            }
            freeze_param = Some(freeze);
        }
        c.finish_arena_edit(pos, pos, off);
    }
    if c.edits.is_empty() {
        return Ok((Cow::Borrowed(source), None));
    }
    Ok((
        Cow::Owned(apply_edits(source, c.edits, &c.arena)),
        freeze_param,
    ))
}

fn pick_fresh_ident(source: &str, base: &str) -> String {
    debug_assert!(!base.is_empty());
    let unescaped = source.contains("\\u").then(|| unescape_js_unicode(source));
    let step = (1..base.len())
        .find(|&k| base.as_bytes()[k..] == base.as_bytes()[..base.len() - k])
        .unwrap_or(base.len());
    let mut base_seen = false;
    let mut suffixes = Vec::new();
    let mut scan = |haystack: &str| {
        let mut rest = haystack;
        while let Some(pos) = rest.find(base) {
            base_seen = true;
            if let Some(n) = parse_fresh_suffix(&rest[pos + base.len()..]) {
                suffixes.push(n);
            }
            rest = &rest[pos + step..];
        }
    };
    scan(source);
    if let Some(u) = unescaped.as_deref() {
        scan(u);
    }
    if !base_seen {
        return base.to_owned();
    }
    // Pigeonhole principle: with `suffixes.len()` observed `{base}{n}_` tokens, at least one
    // non-negative integer in `0..=suffixes.len()` is guaranteed absent from both scans.
    let limit = suffixes.len();
    let mut used = vec![false; limit + 1];
    for n in suffixes {
        if n <= limit {
            used[n] = true;
        }
    }
    let n = used
        .iter()
        .position(|&seen| !seen)
        .expect("pigeonhole guarantees an unused suffix in 0..=limit");
    format!("{base}{n}_")
}

/// Parses a canonical decimal `n` immediately followed by `'_'` (matching `{base}{n}_`).
fn parse_fresh_suffix(after: &str) -> Option<usize> {
    let bytes = after.as_bytes();
    let &first = bytes.first()?;
    if first == b'0' {
        return (bytes.get(1) == Some(&b'_')).then_some(0);
    }
    if !first.is_ascii_digit() {
        return None;
    }
    let mut n = usize::from(first - b'0');
    for &b in &bytes[1..] {
        if b == b'_' {
            return Some(n);
        }
        if !b.is_ascii_digit() {
            return None;
        }
        n = n.checked_mul(10)?.checked_add(usize::from(b - b'0'))?;
    }
    None
}

/// Decodes valid JS `\uXXXX` and `\u{X...}` Unicode escapes into a scratch copy so identifier
/// collision checks catch escaped bindings like `__rune_\u0066reeze` or `__rune_\u{66}reeze`.
fn unescape_js_unicode(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut last = 0usize;
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'\\'
            && bytes[i + 1] == b'u'
            && let Some((ch, next)) = decode_unicode_escape(bytes, i)
        {
            out.push_str(&source[last..i]);
            out.push(ch);
            i = next;
            last = next;
        } else {
            i += 1;
        }
    }
    out.push_str(&source[last..]);
    out
}

fn decode_unicode_escape(bytes: &[u8], start: usize) -> Option<(char, usize)> {
    if bytes.get(start + 2) == Some(&b'{') {
        let mut j = start + 3;
        let mut val = 0u32;
        let mut digits = 0usize;
        while let Some(&b) = bytes.get(j) {
            if b == b'}' {
                if digits == 0 {
                    return None;
                }
                return char::from_u32(val).map(|ch| (ch, j + 1));
            }
            let d = hex_digit(b)?;
            digits += 1;
            val = (val << 4) | d;
            if val > 0x10_FFFF {
                return None;
            }
            j += 1;
        }
        None
    } else {
        let slice = bytes.get(start + 2..start + 6)?;
        let mut val = 0u32;
        for &b in slice {
            val = (val << 4) | hex_digit(b)?;
        }
        char::from_u32(val).map(|ch| (ch, start + 6))
    }
}

fn hex_digit(b: u8) -> Option<u32> {
    match b {
        b'0'..=b'9' => Some(u32::from(b - b'0')),
        b'a'..=b'f' => Some(u32::from(b - b'a' + 10)),
        b'A'..=b'F' => Some(u32::from(b - b'A' + 10)),
        _ => None,
    }
}

fn esm_member(tmp: &str, name: &str) -> String {
    if name == "default" {
        format!("{tmp} && {tmp}.__esModule ? {tmp}.default : {tmp}")
    } else {
        [tmp, prop_access(name).as_str()].concat()
    }
}

struct Collector<'s> {
    path: &'s str,
    source: &'s str,
    edits: Vec<Edit>,
    arena: String,
    error: Option<ScriptError>,
    depth: u32,
    next_mod: usize,
    has_esm: bool,
    templates: Vec<Arc<str>>,
    template_ids: HashMap<Arc<str>, u32>,
    template_prefix: Option<String>,
    attr_scratch: jsx::JsxAttrScratch,
}

impl<'s> Collector<'s> {
    fn push_edit(&mut self, start: usize, end: usize, kind: EditKind) {
        let start = u32::try_from(start).expect("transform edit offset exceeds u32::MAX");
        let end = u32::try_from(end).expect("transform edit offset exceeds u32::MAX");
        let seq = u32::try_from(self.edits.len()).expect("transform edit count exceeds u32::MAX");
        self.edits.push(Edit {
            start,
            end,
            seq,
            kind,
        });
    }

    fn finish_arena_edit(&mut self, start: usize, end: usize, off: usize) {
        let len = self.arena.len() - off;
        let off = u32::try_from(off).expect("transform edit arena exceeds 4 GiB");
        let len = u32::try_from(len).expect("transform edit exceeds 4 GiB");
        self.push_edit(start, end, EditKind::Span { off, len });
    }

    fn erase(&mut self, s: Span) {
        self.erase_range(s.start as usize, s.end as usize);
    }

    /// Erases a statement/declaration span, emitting a leading `;` to prevent ASI merging between
    /// the preceding statement and the following line.
    fn erase_stmt(&mut self, s: Span) {
        if s.start < s.end {
            self.push_edit(s.start as usize, s.end as usize, EditKind::Semicolon);
        }
    }

    fn erase_opt(&mut self, s: Option<Span>) {
        if let Some(s) = s {
            self.erase(s);
        }
    }

    fn erase_range(&mut self, start: usize, end: usize) {
        if start < end {
            self.push_edit(start, end, EditKind::Erase);
        }
    }

    pub(super) fn replace_with(&mut self, start: usize, end: usize, f: impl FnOnce(&mut String)) {
        let off = self.arena.len();
        f(&mut self.arena);
        self.finish_arena_edit(start, end, off);
    }

    pub(super) fn replace_span_with(&mut self, s: Span, f: impl FnOnce(&mut String)) {
        self.replace_with(s.start as usize, s.end as usize, f);
    }

    pub(super) fn insert_with(&mut self, pos: usize, f: impl FnOnce(&mut String)) {
        self.replace_with(pos, pos, f);
    }

    pub(super) fn push_str_edit(&mut self, start: usize, end: usize, text: &str) {
        let off = self.arena.len();
        self.arena.push_str(text);
        self.finish_arena_edit(start, end, off);
    }

    pub(super) fn insert_semicolon(&mut self, pos: usize) {
        self.push_edit(pos, pos, EditKind::Semicolon);
    }

    #[inline]
    pub(super) fn enter_depth(&mut self, span: Span) -> bool {
        if self.error.is_some() {
            return false;
        }
        if self.depth >= MAX_NESTING {
            self.reject_nesting(span);
            return false;
        }
        self.depth += 1;
        true
    }

    #[inline]
    pub(super) fn leave_depth(&mut self) {
        self.depth -= 1;
    }

    #[cold]
    #[inline(never)]
    pub(super) fn reject_nesting(&mut self, span: Span) {
        if self.error.is_none() {
            let (line, col) = byte_to_line_col(self.source, span.start as usize);
            let path = self.path;
            self.error = Some(ScriptError::new(
                ErrorKind::Syntax,
                format!(
                    "{path}:{line}:{col}: Program is nested more than {MAX_NESTING} levels deep."
                ),
            ));
        }
    }

    #[cold]
    #[inline(never)]
    fn reject(&mut self, span: Span, msg: &str) {
        if self.error.is_none() {
            let (line, col) = byte_to_line_col(self.source, span.start as usize);
            let path = self.path;
            self.error = Some(ScriptError::new(
                ErrorKind::Syntax,
                format!(
                    "{path}:{line}:{col}: {msg} (only erasable TypeScript syntax is supported)"
                ),
            ));
        }
    }

    fn erase_stmt_or_reject(&mut self, outer: Span, err_span: Span, allow: bool, msg: &str) {
        if allow {
            self.erase_stmt(outer);
        } else {
            self.reject(err_span, msg);
        }
    }

    fn fresh_mod(&mut self) -> String {
        let id = self.next_mod;
        self.next_mod += 1;
        format!("__m{id}")
    }

    pub(super) fn intern_template(&mut self, body: &str) -> u32 {
        if let Some(&id) = self.template_ids.get(body) {
            return id;
        }
        let id = u32::try_from(self.templates.len()).expect("JSX template count exceeds u32::MAX");
        let shared: Arc<str> = Arc::from(body);
        self.template_ids.insert(Arc::clone(&shared), id);
        self.templates.push(shared);
        let source = self.source;
        self.template_prefix
            .get_or_insert_with(|| pick_fresh_ident(source, "__rune_t"));
        id
    }

    pub(super) fn template_prefix(&self) -> &str {
        self.template_prefix.as_deref().unwrap_or("__rune_t")
    }

    fn handle_ts_decl(&mut self, outer: Span, decl: &Declaration<'_>) -> bool {
        match decl {
            Declaration::TSTypeAliasDeclaration(_)
            | Declaration::TSInterfaceDeclaration(_)
            | Declaration::TSGlobalDeclaration(_) => self.erase_stmt(outer),
            Declaration::TSImportEqualsDeclaration(d) => self.erase_stmt_or_reject(
                outer,
                d.span,
                d.import_kind == ImportOrExportKind::Type,
                "TypeScript `import =` is not supported",
            ),
            Declaration::TSEnumDeclaration(d) => self.erase_stmt_or_reject(
                outer,
                d.span,
                d.declare,
                "TypeScript `enum` requires runtime code generation; use `as const` objects instead",
            ),
            Declaration::TSNamespaceDeclaration(d) => self.erase_stmt_or_reject(
                outer,
                d.span,
                d.declare,
                "TypeScript `namespace`/`module` requires runtime code generation",
            ),
            Declaration::TSExternalModuleDeclaration(d) => self.erase_stmt_or_reject(
                outer,
                d.span,
                d.declare,
                "TypeScript `module` declaration requires runtime code generation",
            ),
            Declaration::VariableDeclaration(v) if v.declare => self.erase_stmt(outer),
            Declaration::FunctionDeclaration(f) if f.declare || f.body.is_none() => {
                self.erase_stmt(outer);
            }
            Declaration::ClassDeclaration(c) if c.declare => self.erase_stmt(outer),
            _ => return false,
        }
        true
    }

    fn next_byte_if(&self, start: usize, limit: usize, ch: u8) -> Option<usize> {
        let bytes = self.source.as_bytes();
        let i = skip_ws_and_comments(bytes, start, limit);
        (i < limit && bytes[i] == ch).then_some(i)
    }

    fn erase_ts_modifiers(&mut self, start: usize, limit: usize) {
        let bytes = self.source.as_bytes();
        let mut i = start;
        while i < limit {
            i = skip_ws_and_comments(bytes, i, limit);
            if i >= limit || !is_ident_start(bytes[i]) {
                break;
            }
            let kw = i;
            while i < limit && is_ident_continue(bytes[i]) {
                i += 1;
            }
            match &self.source[kw..i] {
                "public" | "private" | "protected" | "readonly" | "override" | "abstract"
                | "declare" => self.erase_range(kw, i),
                "static" | "async" | "get" | "set" | "accessor" => {}
                _ => break,
            }
        }
    }

    fn erase_marker(&mut self, key_end: usize, limit: usize, computed: bool, ch: u8) {
        let pos = if computed {
            self.next_byte_if(key_end, limit, b']')
                .map_or(key_end, |i| i + 1)
        } else {
            key_end
        };
        if let Some(i) = self.next_byte_if(pos, limit, ch) {
            self.erase_range(i, i + 1);
        }
    }

    fn erase_field(
        &mut self,
        key: Span,
        end: u32,
        computed: bool,
        opt: bool,
        def: bool,
        ann: Option<Span>,
    ) {
        let limit = ann.map_or(end, |t| t.start) as usize;
        if opt {
            self.erase_marker(key.end as usize, limit, computed, b'?');
        }
        if def {
            self.erase_marker(key.end as usize, limit, computed, b'!');
        }
        self.erase_opt(ann);
    }

    fn erase_keyword_between(&mut self, after: usize, before: usize, kw: &str, end: usize) {
        if let Some(start) = find_last_keyword(self.source, after, before, kw) {
            self.erase_range(start, end);
        }
    }

    fn export_default_item(
        &mut self,
        outer: Span,
        inner_start: u32,
        id: Option<&str>,
        visit: impl FnOnce(&mut Self),
    ) {
        if let Some(name) = id {
            self.erase_range(outer.start as usize, inner_start as usize);
            visit(self);
            self.export_binding(outer.end, "default", name);
        } else {
            let kw_end =
                find_export_default_end(self.source, outer.start as usize, inner_start as usize);
            self.push_str_edit(
                outer.start as usize,
                kw_end,
                "exports.__esModule = true; exports.default =",
            );
            visit(self);
            let pos = outer.end as usize;
            if pos == 0 || self.source.as_bytes().get(pos - 1) != Some(&b';') {
                self.insert_semicolon(pos);
            }
        }
    }

    fn export_binding(&mut self, end: u32, key: &str, local: &str) {
        self.insert_with(end as usize, |out| {
            out.push_str(" exports.__esModule = true; exports.");
            out.push_str(key);
            out.push_str(" = ");
            out.push_str(local);
            out.push(';');
        });
    }

    fn emit_export_list(
        &mut self,
        span: Span,
        kind: ImportOrExportKind,
        specifiers: &[ExportSpecifier<'_>],
        source: Option<&StringLiteral<'_>>,
    ) {
        self.has_esm = true;
        if kind == ImportOrExportKind::Type {
            return self.erase_stmt(span);
        }
        let specs: Vec<_> = specifiers
            .iter()
            .filter(|s| s.export_kind != ImportOrExportKind::Type)
            .collect();
        if specs.is_empty() {
            if specifiers.is_empty()
                && let Some(src) = source
            {
                let lit = str_lit(src);
                return self.replace_span_with(span, |out| {
                    out.push_str("require(");
                    write_js_string_literal(&lit, out);
                    out.push_str(");");
                });
            }
            return self.erase_stmt(span);
        }
        let tmp = source.map(|src| (self.fresh_mod(), src));
        self.replace_span_with(span, |out| {
            if let Some((t, src)) = &tmp {
                write!(out, "const {t} = require(").ok();
                write_js_string_literal(&str_lit(src), out);
                out.push_str("); exports.__esModule = true;");
            } else {
                out.push_str("exports.__esModule = true;");
            }
            for spec in specs {
                let local = export_name_str(&spec.local);
                let exported = export_name_str(&spec.exported);
                let rhs = match &tmp {
                    Some((t, _)) => esm_member(t, &local),
                    None => local.into_owned(),
                };
                write!(out, " exports{} = {rhs};", prop_access(&exported)).ok();
            }
        });
    }
}

#[cfg(test)]
mod tests;
