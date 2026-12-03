//! Zero-config TypeScript type erasure, JSX lowering, and ESM-to-CJS lowering using Oxc.
//!
//! Preserves 1:1 original line numbers across every erased TypeScript span, lowered JSX element,
//! and rewritten ESM import/export statement so runtime stack traces and syntax diagnostics point
//! directly to the author's `.ts` / `.tsx` / `.jsx` / `.js` source lines.

use std::borrow::Cow;

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    AccessorPropertyType, ArrowFunctionExpression, CallExpression, CatchParameter, Class,
    ClassElement, Declaration, ExportAllDeclaration, ExportDeclaration, ExportDefaultDeclaration,
    ExportDefaultDeclarationKind, ExportFromDeclaration, ExportNamedDeclaration, ExportSpecifier,
    FormalParameter, FormalParameterRest, Function, ImportDeclaration, ImportDeclarationSpecifier,
    ImportOrExportKind, JSXElement, JSXFragment, MethodDefinitionType, NewExpression,
    PropertyDefinitionType, Statement, StringLiteral, TSAsExpression, TSExportAssignment,
    TSInstantiationExpression, TSNamespaceExportDeclaration, TSNonNullExpression,
    TSSatisfiesExpression, TSTypeAnnotation, TSTypeAssertion, TaggedTemplateExpression,
    VariableDeclarator,
};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::{ParseOptions, Parser};
use oxc_span::{GetSpan, SourceType, Span};
use oxc_syntax::scope::ScopeFlags;

mod jsx;
mod text;

use crate::{ErrorKind, ScriptError};
use text::{
    Edit, apply_edits, byte_to_line_col, collect_binding_names, contains_esm_keyword,
    export_name_str, find_export_default_end, find_last_keyword, is_ident_continue, is_ident_start,
    js_string_literal, needs_asi_semicolon, prop_access, skip_ws_and_comments, str_lit,
};

/// Transforms TypeScript (`.ts`/`.tsx`), JSX (`.jsx`/`.tsx`), and ESM (`import`/`export`)
/// modules into plain CommonJS JS while keeping line numbers identical to the input.
///
/// Plain CommonJS `.js` files with no `import`/`export` tokens bypass parsing completely.
pub(crate) fn transform<'a>(path: &str, source: &'a str) -> Result<Cow<'a, str>, ScriptError> {
    let is_tsx = path.ends_with(".tsx");
    let is_jsx = path.ends_with(".jsx");
    let is_ts = path.ends_with(".ts");
    if !is_ts && !is_tsx && !is_jsx && !contains_esm_keyword(source) {
        return Ok(Cow::Borrowed(source));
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
            .unwrap_or_else(|| format!("{path}: "));
        return Err(ScriptError::new(
            ErrorKind::Syntax,
            format!("{loc}{}", diag.message),
        ));
    }
    let mut c = Collector {
        path,
        source,
        edits: Vec::new(),
        error: None,
        next_mod: 0,
        has_esm: false,
    };
    c.visit_program(&ret.program);
    if let Some(err) = c.error {
        return Err(err);
    }
    if c.has_esm {
        c.insert(0, "\"use strict\"; ".to_owned());
    }
    if c.edits.is_empty() {
        return Ok(Cow::Borrowed(source));
    }
    Ok(Cow::Owned(apply_edits(source, c.edits)))
}

struct Collector<'s> {
    path: &'s str,
    source: &'s str,
    edits: Vec<Edit>,
    error: Option<ScriptError>,
    next_mod: usize,
    has_esm: bool,
}

impl<'s> Collector<'s> {
    fn erase(&mut self, s: Span) {
        self.erase_range(s.start as usize, s.end as usize);
    }

    /// Erases a statement/declaration span, emitting a leading `;` to prevent ASI merging between
    /// the preceding statement and the following line.
    fn erase_stmt(&mut self, s: Span) {
        let (start, end) = (s.start as usize, s.end as usize);
        if start < end {
            self.edits.push(Edit {
                start,
                end,
                text: Some(";".to_owned()),
            });
        }
    }

    fn erase_opt(&mut self, s: Option<Span>) {
        if let Some(s) = s {
            self.erase(s);
        }
    }

    fn erase_range(&mut self, start: usize, end: usize) {
        if start < end {
            self.edits.push(Edit {
                start,
                end,
                text: None,
            });
        }
    }

    fn replace(&mut self, start: usize, end: usize, text: String) {
        self.edits.push(Edit {
            start,
            end,
            text: Some(text),
        });
    }

    fn insert(&mut self, pos: usize, text: String) {
        self.edits.push(Edit {
            start: pos,
            end: pos,
            text: Some(text),
        });
    }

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

    fn erase_char_after(&mut self, after: usize, limit: usize, ch: u8) {
        let bytes = self.source.as_bytes();
        let i = skip_ws_and_comments(bytes, after, limit);
        if i < limit && bytes[i] == ch {
            self.erase_range(i, i + 1);
        }
    }

    fn erase_member_marker(&mut self, key_end: usize, limit: usize, computed: bool, ch: u8) {
        let bytes = self.source.as_bytes();
        let mut pos = key_end;
        if computed {
            pos = skip_ws_and_comments(bytes, pos, limit);
            if pos < limit && bytes[pos] == b']' {
                pos += 1;
            }
        }
        self.erase_char_after(pos, limit, ch);
    }

    fn erase_keyword_between(&mut self, after: usize, before: usize, kw: &str, end: usize) {
        if let Some(start) = find_last_keyword(self.source, after, before, kw) {
            self.erase_range(start, end);
        }
    }

    fn export_default_prefix(&mut self, span: Span, inner_start: u32) {
        let kw_end =
            find_export_default_end(self.source, span.start as usize, inner_start as usize);
        self.replace(
            span.start as usize,
            kw_end,
            "exports.__esModule = true; exports.default =".to_owned(),
        );
    }

    fn ensure_trailing_semi(&mut self, end: u32) {
        let pos = end as usize;
        if pos == 0 || self.source.as_bytes().get(pos - 1) != Some(&b';') {
            self.insert(pos, ";".to_owned());
        }
    }

    fn export_binding(&mut self, end: u32, key: &str, local: &str) {
        self.insert(
            end as usize,
            format!(" exports.__esModule = true; exports.{key} = {local};"),
        );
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
                let lit = js_string_literal(&str_lit(src));
                return self.replace(
                    span.start as usize,
                    span.end as usize,
                    format!("require({lit});"),
                );
            }
            return self.erase_stmt(span);
        }
        let (tmp, mut out) = match source {
            Some(src) => {
                let t = self.fresh_mod();
                let lit = js_string_literal(&str_lit(src));
                let s = format!("const {t} = require({lit}); exports.__esModule = true;");
                (Some(t), s)
            }
            None => (None, String::from("exports.__esModule = true;")),
        };
        for spec in specs {
            let local = export_name_str(&spec.local);
            let exported = export_name_str(&spec.exported);
            let rhs = match &tmp {
                Some(t) if local == "default" => {
                    format!("{t} && {t}.__esModule ? {t}.default : {t}")
                }
                Some(t) => format!("{t}{}", prop_access(&local)),
                None => local.into_owned(),
            };
            out.push_str(&format!(" exports{} = {rhs};", prop_access(&exported)));
        }
        self.replace(span.start as usize, span.end as usize, out);
    }
}

impl<'a> Visit<'a> for Collector<'_> {
    fn visit_statement(&mut self, it: &Statement<'a>) {
        if self.error.is_some() {
            return;
        }
        let guard_asi = matches!(
            it,
            Statement::ExpressionStatement(_)
                | Statement::VariableDeclaration(_)
                | Statement::ReturnStatement(_)
                | Statement::ThrowStatement(_)
        );
        walk::walk_statement(self, it);
        if guard_asi {
            let end = it.span().end as usize;
            if needs_asi_semicolon(self.source, end) {
                self.insert(end, ";".to_owned());
            }
        }
    }

    fn visit_declaration(&mut self, it: &Declaration<'a>) {
        if !self.handle_ts_decl(it.span(), it) {
            walk::walk_declaration(self, it);
        }
    }

    fn visit_ts_type_annotation(&mut self, _it: &TSTypeAnnotation<'a>) {}

    fn visit_ts_namespace_export_declaration(&mut self, it: &TSNamespaceExportDeclaration<'a>) {
        self.erase_stmt(it.span);
    }

    fn visit_ts_export_assignment(&mut self, it: &TSExportAssignment<'a>) {
        self.reject(
            it.span,
            "TypeScript `export =` is not supported; use `export default` or `module.exports =`",
        );
    }

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        if it.definite {
            let limit = it
                .type_annotation
                .as_ref()
                .map_or(it.span.end, |t| t.span.start) as usize;
            self.erase_char_after(it.id.span().end as usize, limit, b'!');
        }
        self.erase_opt(it.type_annotation.as_ref().map(|a| a.span));
        walk::walk_variable_declarator(self, it);
    }

    fn visit_catch_parameter(&mut self, it: &CatchParameter<'a>) {
        self.erase_opt(it.type_annotation.as_ref().map(|a| a.span));
        walk::walk_catch_parameter(self, it);
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        if it.declare || it.body.is_none() {
            return self.erase_stmt(it.span);
        }
        self.erase_opt(it.type_parameters.as_ref().map(|t| t.span));
        if let Some(tp) = &it.this_param {
            let bytes = self.source.as_bytes();
            let limit = it.params.span.end as usize;
            let after = skip_ws_and_comments(bytes, tp.span.end as usize, limit);
            let end = if after < limit && bytes[after] == b',' {
                after + 1
            } else {
                tp.span.end as usize
            };
            self.erase_range(tp.span.start as usize, end);
        }
        self.erase_opt(it.return_type.as_ref().map(|t| t.span));
        walk::walk_function(self, it, flags);
    }

    fn visit_formal_parameter(&mut self, it: &FormalParameter<'a>) {
        if it.accessibility.is_some() || it.readonly || it.r#override {
            return self.reject(
                it.span,
                "TypeScript constructor parameter properties require runtime code generation",
            );
        }
        if it.optional {
            let limit = it
                .type_annotation
                .as_ref()
                .map_or(it.span.end, |t| t.span.start) as usize;
            self.erase_char_after(it.pattern.span().end as usize, limit, b'?');
        }
        self.erase_opt(it.type_annotation.as_ref().map(|a| a.span));
        walk::walk_formal_parameter(self, it);
    }

    fn visit_formal_parameter_rest(&mut self, it: &FormalParameterRest<'a>) {
        self.erase_opt(it.type_annotation.as_ref().map(|a| a.span));
        walk::walk_formal_parameter_rest(self, it);
    }

    fn visit_class(&mut self, it: &Class<'a>) {
        if it.declare {
            return self.erase_stmt(it.span);
        }
        if it.r#abstract {
            let start = it.decorators.last().map_or(it.span.start, |d| d.span.end) as usize;
            self.erase_ts_modifiers(start, it.body.span.start as usize);
        }
        self.erase_opt(it.type_parameters.as_ref().map(|t| t.span));
        self.erase_opt(
            it.heritage
                .as_ref()
                .and_then(|h| h.type_arguments.as_ref())
                .map(|t| t.span),
        );
        if let (Some(first), Some(last)) = (it.implements.first(), it.implements.last()) {
            let after = it
                .heritage
                .as_ref()
                .map(|h| h.expression.span().end)
                .or_else(|| it.type_parameters.as_ref().map(|t| t.span.end))
                .or_else(|| it.id.as_ref().map(|id| id.span.end))
                .unwrap_or(it.span.start) as usize;
            self.erase_keyword_between(
                after,
                first.span.start as usize,
                "implements",
                last.span.end as usize,
            );
        }
        walk::walk_class(self, it);
    }

    fn visit_class_element(&mut self, it: &ClassElement<'a>) {
        match it {
            ClassElement::TSIndexSignature(sig) => self.erase_stmt(sig.span),
            ClassElement::MethodDefinition(m) => {
                if m.r#type == MethodDefinitionType::TSAbstractMethodDefinition
                    || m.value.body.is_none()
                {
                    return self.erase_stmt(m.span);
                }
                let start = m.decorators.last().map_or(m.span.start, |d| d.span.end) as usize;
                self.erase_ts_modifiers(start, m.key.span().start as usize);
                if m.optional {
                    self.erase_member_marker(
                        m.key.span().end as usize,
                        m.value.span.end as usize,
                        m.computed,
                        b'?',
                    );
                }
                walk::walk_method_definition(self, m);
            }
            ClassElement::PropertyDefinition(p) => {
                if p.declare || p.r#type == PropertyDefinitionType::TSAbstractPropertyDefinition {
                    return self.erase_stmt(p.span);
                }
                let start = p.decorators.last().map_or(p.span.start, |d| d.span.end) as usize;
                self.erase_ts_modifiers(start, p.key.span().start as usize);
                let limit = p
                    .type_annotation
                    .as_ref()
                    .map_or(p.span.end, |t| t.span.start) as usize;
                if p.optional {
                    self.erase_member_marker(p.key.span().end as usize, limit, p.computed, b'?');
                }
                if p.definite {
                    self.erase_member_marker(p.key.span().end as usize, limit, p.computed, b'!');
                }
                self.erase_opt(p.type_annotation.as_ref().map(|a| a.span));
                walk::walk_property_definition(self, p);
            }
            ClassElement::AccessorProperty(a) => {
                if a.r#type == AccessorPropertyType::TSAbstractAccessorProperty {
                    return self.erase_stmt(a.span);
                }
                let start = a.decorators.last().map_or(a.span.start, |d| d.span.end) as usize;
                self.erase_ts_modifiers(start, a.key.span().start as usize);
                let limit = a
                    .type_annotation
                    .as_ref()
                    .map_or(a.span.end, |t| t.span.start) as usize;
                if a.definite {
                    self.erase_member_marker(a.key.span().end as usize, limit, a.computed, b'!');
                }
                self.erase_opt(a.type_annotation.as_ref().map(|t| t.span));
                walk::walk_accessor_property(self, a);
            }
            ClassElement::StaticBlock(_) => walk::walk_class_element(self, it),
        }
    }

    // Node-level expression & assignment-target visitors so `ChainElement` (`obj?.fn<T>()`,
    // `obj?.v!`) and `SimpleAssignmentTarget` (`a! = 1`, `(a as any) = 2`, `a!++`) are all erased.

    fn visit_ts_as_expression(&mut self, it: &TSAsExpression<'a>) {
        self.erase_keyword_between(
            it.expression.span().end as usize,
            it.type_annotation.span().start as usize,
            "as",
            it.span.end as usize,
        );
        self.visit_expression(&it.expression);
    }

    fn visit_ts_satisfies_expression(&mut self, it: &TSSatisfiesExpression<'a>) {
        self.erase_keyword_between(
            it.expression.span().end as usize,
            it.type_annotation.span().start as usize,
            "satisfies",
            it.span.end as usize,
        );
        self.visit_expression(&it.expression);
    }

    fn visit_ts_non_null_expression(&mut self, it: &TSNonNullExpression<'a>) {
        let end = it.span.end as usize;
        if end > 0 && self.source.as_bytes().get(end - 1) == Some(&b'!') {
            self.erase_range(end - 1, end);
        }
        self.visit_expression(&it.expression);
    }

    fn visit_ts_type_assertion(&mut self, it: &TSTypeAssertion<'a>) {
        self.reject(
            it.span,
            "TypeScript angle-bracket type assertion `<T>expr` is not supported; use `expr as T` instead",
        );
    }

    fn visit_ts_instantiation_expression(&mut self, it: &TSInstantiationExpression<'a>) {
        self.erase(it.type_arguments.span);
        self.visit_expression(&it.expression);
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        self.erase_opt(it.type_parameters.as_ref().map(|t| t.span));
        self.erase_opt(it.return_type.as_ref().map(|t| t.span));
        walk::walk_arrow_function_expression(self, it);
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        self.erase_opt(it.type_arguments.as_ref().map(|t| t.span));
        walk::walk_call_expression(self, it);
    }

    fn visit_new_expression(&mut self, it: &NewExpression<'a>) {
        self.erase_opt(it.type_arguments.as_ref().map(|t| t.span));
        walk::walk_new_expression(self, it);
    }

    fn visit_tagged_template_expression(&mut self, it: &TaggedTemplateExpression<'a>) {
        self.erase_opt(it.type_arguments.as_ref().map(|t| t.span));
        walk::walk_tagged_template_expression(self, it);
    }

    fn visit_jsx_element(&mut self, it: &JSXElement<'a>) {
        let lowered = jsx::lower_element(self, it);
        self.replace(it.span.start as usize, it.span.end as usize, lowered);
    }

    fn visit_jsx_fragment(&mut self, it: &JSXFragment<'a>) {
        let lowered = jsx::lower_fragment(self, it);
        self.replace(it.span.start as usize, it.span.end as usize, lowered);
    }

    fn visit_import_declaration(&mut self, it: &ImportDeclaration<'a>) {
        self.has_esm = true;
        if it.import_kind == ImportOrExportKind::Type {
            return self.erase_stmt(it.span);
        }
        let lit = js_string_literal(&str_lit(&it.source));
        let Some(specs) = it.specifiers.as_deref().filter(|s| !s.is_empty()) else {
            return self.replace(
                it.span.start as usize,
                it.span.end as usize,
                format!("require({lit});"),
            );
        };
        let (mut def, mut ns, mut named) = (None, None, Vec::new());
        for s in specs {
            match s {
                ImportDeclarationSpecifier::ImportDefaultSpecifier(d) => {
                    def = Some(d.local.name.as_str());
                }
                ImportDeclarationSpecifier::ImportNamespaceSpecifier(n) => {
                    ns = Some(n.local.name.as_str());
                }
                ImportDeclarationSpecifier::ImportSpecifier(n)
                    if n.import_kind != ImportOrExportKind::Type =>
                {
                    named.push((export_name_str(&n.imported), n.local.name.as_str()));
                }
                ImportDeclarationSpecifier::ImportSpecifier(_) => {}
            }
        }
        if def.is_none() && ns.is_none() && named.is_empty() {
            return self.erase_stmt(it.span);
        }
        let code = if def.is_none()
            && named.is_empty()
            && let Some(ns) = ns
        {
            format!("const {ns} = require({lit});")
        } else {
            let tmp = self.fresh_mod();
            let mut out = format!("const {tmp} = require({lit})");
            if let Some(d) = def {
                out.push_str(&format!(
                    ", {d} = {tmp} && {tmp}.__esModule ? {tmp}.default : {tmp}"
                ));
            }
            if let Some(n) = ns {
                out.push_str(&format!(", {n} = {tmp}"));
            }
            for (imp, loc) in named {
                if imp == "default" {
                    out.push_str(&format!(
                        ", {loc} = {tmp} && {tmp}.__esModule ? {tmp}.default : {tmp}"
                    ));
                } else {
                    out.push_str(&format!(", {loc} = {tmp}{}", prop_access(&imp)));
                }
            }
            out.push(';');
            out
        };
        self.replace(it.span.start as usize, it.span.end as usize, code);
    }

    fn visit_export_declaration(&mut self, it: &ExportDeclaration<'a>) {
        self.has_esm = true;
        if self.handle_ts_decl(it.span, &it.declaration) {
            return;
        }
        self.erase_range(it.span.start as usize, it.declaration.span().start as usize);
        match &it.declaration {
            Declaration::VariableDeclaration(var) => {
                self.visit_variable_declaration(var);
                let mut names = Vec::new();
                var.declarations
                    .iter()
                    .for_each(|d| collect_binding_names(&d.id, &mut names));
                if !names.is_empty() {
                    let mut suffix = String::from("; exports.__esModule = true;");
                    for n in names {
                        suffix.push_str(&format!(" exports.{n} = {n};"));
                    }
                    self.insert(it.span.end as usize, suffix);
                }
            }
            Declaration::FunctionDeclaration(f) => {
                self.visit_function(f, ScopeFlags::Function);
                if let Some(id) = &f.id {
                    self.export_binding(it.span.end, id.name.as_str(), id.name.as_str());
                }
            }
            Declaration::ClassDeclaration(c) => {
                self.visit_class(c);
                if let Some(id) = &c.id {
                    self.export_binding(it.span.end, id.name.as_str(), id.name.as_str());
                }
            }
            _ => {}
        }
    }

    fn visit_export_default_declaration(&mut self, it: &ExportDefaultDeclaration<'a>) {
        self.has_esm = true;
        match &it.declaration {
            ExportDefaultDeclarationKind::TSInterfaceDeclaration(_) => self.erase_stmt(it.span),
            ExportDefaultDeclarationKind::FunctionDeclaration(f)
                if f.declare || f.body.is_none() =>
            {
                self.erase_stmt(it.span);
            }
            ExportDefaultDeclarationKind::FunctionDeclaration(f) => {
                if let Some(id) = &f.id {
                    self.erase_range(it.span.start as usize, f.span.start as usize);
                    self.visit_function(f, ScopeFlags::Function);
                    self.export_binding(it.span.end, "default", id.name.as_str());
                } else {
                    self.export_default_prefix(it.span, f.span.start);
                    self.visit_function(f, ScopeFlags::Function);
                    self.ensure_trailing_semi(it.span.end);
                }
            }
            ExportDefaultDeclarationKind::ClassDeclaration(c) if c.declare => {
                self.erase_stmt(it.span);
            }
            ExportDefaultDeclarationKind::ClassDeclaration(c) => {
                if let Some(id) = &c.id {
                    self.erase_range(it.span.start as usize, c.span.start as usize);
                    self.visit_class(c);
                    self.export_binding(it.span.end, "default", id.name.as_str());
                } else {
                    self.export_default_prefix(it.span, c.span.start);
                    self.visit_class(c);
                    self.ensure_trailing_semi(it.span.end);
                }
            }
            other => {
                self.export_default_prefix(it.span, other.span().start);
                walk::walk_export_default_declaration_kind(self, other);
                self.ensure_trailing_semi(it.span.end);
            }
        }
    }

    fn visit_export_named_declaration(&mut self, it: &ExportNamedDeclaration<'a>) {
        self.emit_export_list(it.span, it.export_kind, &it.specifiers, None);
    }

    fn visit_export_from_declaration(&mut self, it: &ExportFromDeclaration<'a>) {
        self.emit_export_list(it.span, it.export_kind, &it.specifiers, Some(&it.source));
    }

    fn visit_export_all_declaration(&mut self, it: &ExportAllDeclaration<'a>) {
        self.has_esm = true;
        if it.export_kind == ImportOrExportKind::Type {
            return self.erase_stmt(it.span);
        }
        let lit = js_string_literal(&str_lit(&it.source));
        let t = self.fresh_mod();
        let code = if let Some(exp) = &it.exported {
            format!(
                "const {t} = require({lit}); exports.__esModule = true; exports{} = {t};",
                prop_access(&export_name_str(exp))
            )
        } else {
            format!(
                "const {t} = require({lit}); exports.__esModule = true; if ({t} && (typeof {t} === \"object\" || typeof {t} === \"function\")) {{ for (const __k of Object.keys({t})) {{ if (__k !== \"default\" && __k !== \"__esModule\") exports[__k] = {t}[__k]; }} }}"
            )
        };
        self.replace(it.span.start as usize, it.span.end as usize, code);
    }
}

#[cfg(test)]
mod tests;
