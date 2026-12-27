//! Walks the Oxc AST to collect TypeScript erasures, JSX replacements, and CommonJS rewrites.

use std::fmt::Write as _;

use oxc_ast::ast::{
    AccessorPropertyType, ArrowFunctionExpression, AssignmentTarget, BindingPattern,
    CallExpression, CatchParameter, Class, ClassElement, Declaration, ExportAllDeclaration,
    ExportDeclaration, ExportDefaultDeclaration, ExportDefaultDeclarationKind,
    ExportFromDeclaration, ExportNamedDeclaration, Expression, FormalParameter,
    FormalParameterRest, Function, ImportDeclaration, ImportDeclarationSpecifier,
    ImportOrExportKind, JSXElement, JSXFragment, MethodDefinitionType, NewExpression,
    PropertyDefinitionType, Statement, TSAsExpression, TSClassImplements, TSExportAssignment,
    TSInstantiationExpression, TSNamespaceExportDeclaration, TSNonNullExpression,
    TSSatisfiesExpression, TSType, TSTypeAnnotation, TSTypeAssertion, TSTypeParameterDeclaration,
    TSTypeParameterInstantiation, TaggedTemplateExpression, VariableDeclarator,
};
use oxc_ast_visit::{Visit, walk};
use oxc_span::GetSpan;
use oxc_syntax::scope::ScopeFlags;

use super::text::{
    collect_binding_names, export_name_str, needs_asi_semicolon, prop_access, str_lit,
    write_js_string_literal,
};
use super::{Collector, MAX_NESTING, esm_member, jsx};

macro_rules! erase_and_walk {
    ($lt:lifetime; $($visit:ident($ty:ident) => $walk:ident [$($field:ident),+]);+ $(;)?) => {
        $(fn $visit(&mut self, it: &$ty<$lt>) {
            $(self.erase_opt(it.$field.as_ref().map(|n| n.span));)+
            walk::$walk(self, it);
        })+
    };
}

macro_rules! visit_type_op {
    ($lt:lifetime; $($visit:ident($ty:ident) => $kw:literal);+ $(;)?) => {
        $(fn $visit(&mut self, it: &$ty<$lt>) {
            self.erase_keyword_between(
                it.expression.span().end as usize,
                it.type_annotation.span().start as usize,
                $kw,
                it.span.end as usize,
            );
            self.visit_expression(&it.expression);
        })+
    };
}

impl<'a> Visit<'a> for Collector<'_> {
    fn visit_statement(&mut self, it: &Statement<'a>) {
        if !self.enter_depth(it.span()) {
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
        if self.error.is_none() && guard_asi {
            let end = it.span().end as usize;
            if needs_asi_semicolon(self.source, end) {
                self.insert_semicolon(end);
            }
        }
        self.leave_depth();
    }

    fn visit_expression(&mut self, mut it: &Expression<'a>) {
        let mut steps = 0u32;
        loop {
            if self.error.is_some() {
                return;
            }
            if self.depth.saturating_add(steps) >= MAX_NESTING {
                self.reject_nesting(it.span());
                return;
            }
            match it {
                Expression::StaticMemberExpression(m) => {
                    it = &m.object;
                    steps += 1;
                }
                Expression::PrivateFieldExpression(m) => {
                    it = &m.object;
                    steps += 1;
                }
                Expression::ParenthesizedExpression(p) => {
                    it = &p.expression;
                    steps += 1;
                }
                Expression::TSAsExpression(a) => {
                    self.erase_keyword_between(
                        a.expression.span().end as usize,
                        a.type_annotation.span().start as usize,
                        "as",
                        a.span.end as usize,
                    );
                    it = &a.expression;
                    steps += 1;
                }
                Expression::TSSatisfiesExpression(s) => {
                    self.erase_keyword_between(
                        s.expression.span().end as usize,
                        s.type_annotation.span().start as usize,
                        "satisfies",
                        s.span.end as usize,
                    );
                    it = &s.expression;
                    steps += 1;
                }
                Expression::TSNonNullExpression(n) => {
                    let end = n.span.end as usize;
                    if end > 0 && self.source.as_bytes().get(end - 1) == Some(&b'!') {
                        self.erase_range(end - 1, end);
                    }
                    it = &n.expression;
                    steps += 1;
                }
                Expression::TSInstantiationExpression(i) => {
                    self.erase(i.type_arguments.span);
                    it = &i.expression;
                    steps += 1;
                }
                _ => break,
            }
        }
        self.depth += steps + 1;
        walk::walk_expression(self, it);
        self.depth -= steps + 1;
    }

    fn visit_binding_pattern(&mut self, it: &BindingPattern<'a>) {
        if !self.enter_depth(it.span()) {
            return;
        }
        walk::walk_binding_pattern(self, it);
        self.leave_depth();
    }

    fn visit_assignment_target(&mut self, it: &AssignmentTarget<'a>) {
        if !self.enter_depth(it.span()) {
            return;
        }
        walk::walk_assignment_target(self, it);
        self.leave_depth();
    }

    fn visit_declaration(&mut self, it: &Declaration<'a>) {
        if !self.handle_ts_decl(it.span(), it) {
            walk::walk_declaration(self, it);
        }
    }

    fn visit_ts_type_annotation(&mut self, _it: &TSTypeAnnotation<'a>) {}

    fn visit_ts_type(&mut self, _it: &TSType<'a>) {}

    fn visit_ts_type_parameter_declaration(&mut self, _it: &TSTypeParameterDeclaration<'a>) {}

    fn visit_ts_type_parameter_instantiation(&mut self, _it: &TSTypeParameterInstantiation<'a>) {}

    fn visit_ts_class_implements(&mut self, _it: &TSClassImplements<'a>) {}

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
        let ann = it.type_annotation.as_ref().map(|a| a.span);
        self.erase_field(it.id.span(), it.span.end, false, false, it.definite, ann);
        walk::walk_variable_declarator(self, it);
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        if it.declare || it.body.is_none() {
            return self.erase_stmt(it.span);
        }
        self.erase_opt(it.type_parameters.as_ref().map(|t| t.span));
        if let Some(tp) = &it.this_param {
            let end = self
                .next_byte_if(tp.span.end as usize, it.params.span.end as usize, b',')
                .map_or(tp.span.end as usize, |i| i + 1);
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
        let ann = it.type_annotation.as_ref().map(|a| a.span);
        self.erase_field(
            it.pattern.span(),
            it.span.end,
            false,
            it.optional,
            false,
            ann,
        );
        walk::walk_formal_parameter(self, it);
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
                    self.erase_marker(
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
                let ann = p.type_annotation.as_ref().map(|a| a.span);
                self.erase_field(
                    p.key.span(),
                    p.span.end,
                    p.computed,
                    p.optional,
                    p.definite,
                    ann,
                );
                walk::walk_property_definition(self, p);
            }
            ClassElement::AccessorProperty(a) => {
                if a.r#type == AccessorPropertyType::TSAbstractAccessorProperty {
                    return self.erase_stmt(a.span);
                }
                let start = a.decorators.last().map_or(a.span.start, |d| d.span.end) as usize;
                self.erase_ts_modifiers(start, a.key.span().start as usize);
                let ann = a.type_annotation.as_ref().map(|t| t.span);
                self.erase_field(a.key.span(), a.span.end, a.computed, false, a.definite, ann);
                walk::walk_accessor_property(self, a);
            }
            ClassElement::StaticBlock(_) => walk::walk_class_element(self, it),
        }
    }

    // Node-level expression & assignment-target visitors so `ChainElement` (`obj?.fn<T>()`,
    // `obj?.v!`) and `SimpleAssignmentTarget` (`a! = 1`, `(a as any) = 2`, `a!++`) are all erased.

    visit_type_op! { 'a;
        visit_ts_as_expression(TSAsExpression) => "as";
        visit_ts_satisfies_expression(TSSatisfiesExpression) => "satisfies";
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

    erase_and_walk! { 'a;
        visit_catch_parameter(CatchParameter) => walk_catch_parameter [type_annotation];
        visit_formal_parameter_rest(FormalParameterRest) => walk_formal_parameter_rest [type_annotation];
        visit_arrow_function_expression(ArrowFunctionExpression) => walk_arrow_function_expression [type_parameters, return_type];
        visit_call_expression(CallExpression) => walk_call_expression [type_arguments];
        visit_new_expression(NewExpression) => walk_new_expression [type_arguments];
        visit_tagged_template_expression(TaggedTemplateExpression) => walk_tagged_template_expression [type_arguments];
    }

    fn visit_jsx_element(&mut self, it: &JSXElement<'a>) {
        jsx::visit_element(self, it);
    }

    fn visit_jsx_fragment(&mut self, it: &JSXFragment<'a>) {
        jsx::visit_fragment(self, it);
    }

    fn visit_import_declaration(&mut self, it: &ImportDeclaration<'a>) {
        self.has_esm = true;
        if it.import_kind == ImportOrExportKind::Type {
            return self.erase_stmt(it.span);
        }
        let src = str_lit(&it.source);
        let Some(specs) = it.specifiers.as_deref().filter(|s| !s.is_empty()) else {
            return self.replace_span_with(it.span, |out| {
                out.push_str("require(");
                write_js_string_literal(&src, out);
                out.push_str(");");
            });
        };
        let (mut def, mut ns, mut named) = (None, None, Vec::with_capacity(specs.len()));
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
        if def.is_none()
            && named.is_empty()
            && let Some(ns) = ns
        {
            self.replace_span_with(it.span, |out| {
                out.push_str("const ");
                out.push_str(ns);
                out.push_str(" = require(");
                write_js_string_literal(&src, out);
                out.push_str(");");
            });
        } else {
            let tmp = self.fresh_mod();
            self.replace_span_with(it.span, |out| {
                write!(out, "const {tmp} = require(").ok();
                write_js_string_literal(&src, out);
                out.push(')');
                if let Some(d) = def {
                    write!(out, ", {d} = {}", esm_member(&tmp, "default")).ok();
                }
                if let Some(n) = ns {
                    write!(out, ", {n} = {tmp}").ok();
                }
                for (imp, loc) in named {
                    write!(out, ", {loc} = {}", esm_member(&tmp, &imp)).ok();
                }
                out.push(';');
            });
        }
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
                let mut names = Vec::with_capacity(var.declarations.len());
                var.declarations
                    .iter()
                    .for_each(|d| collect_binding_names(&d.id, &mut names));
                if !names.is_empty() {
                    self.insert_with(it.span.end as usize, |out| {
                        out.push_str("; exports.__esModule = true;");
                        for n in names {
                            write!(out, " exports.{n} = {n};").ok();
                        }
                    });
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
            ExportDefaultDeclarationKind::ClassDeclaration(c) if c.declare => {
                self.erase_stmt(it.span);
            }
            ExportDefaultDeclarationKind::FunctionDeclaration(f) => {
                let id = f.id.as_ref().map(|id| id.name.as_str());
                self.export_default_item(it.span, f.span.start, id, |this| {
                    this.visit_function(f, ScopeFlags::Function);
                });
            }
            ExportDefaultDeclarationKind::ClassDeclaration(c) => {
                let id = c.id.as_ref().map(|id| id.name.as_str());
                self.export_default_item(it.span, c.span.start, id, |this| this.visit_class(c));
            }
            other => {
                self.export_default_item(it.span, other.span().start, None, |this| {
                    walk::walk_export_default_declaration_kind(this, other);
                });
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
        let src = str_lit(&it.source);
        let t = self.fresh_mod();
        self.replace_span_with(it.span, |out| {
            write!(out, "const {t} = require(").ok();
            write_js_string_literal(&src, out);
            if let Some(exp) = &it.exported {
                write!(
                    out,
                    "); exports.__esModule = true; exports{} = {t};",
                    prop_access(&export_name_str(exp))
                )
                .ok();
            } else {
                write!(
                    out,
                    "); exports.__esModule = true; if ({t} && (typeof {t} === \"object\" || typeof {t} === \"function\")) {{ for (const __k of Object.keys({t})) {{ if (__k !== \"default\" && __k !== \"__esModule\") exports[__k] = {t}[__k]; }} }}"
                )
                .ok();
            }
        });
    }
}
