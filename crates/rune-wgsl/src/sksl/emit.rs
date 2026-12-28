//! Type-aware SkSL/AGSL AST to WGSL emitter.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use super::ast::*;
use super::expr::{emit_binary, inc_step, is_multi_swizzle, normalize_swizzle};
use super::prelude::{HelperFlags, emit_bindings, emit_entry_points, emit_helpers};
use super::{
    CHILD_META_BYTES, HEADER_BYTES, MAX_CHILD_SHADERS, MAX_NESTING_DEPTH, MAX_OUTPUT_BYTES,
    MAX_UNIFORM_BYTES, MAX_UNIFORMS, SkslChild, SkslError, SkslOptions, SkslProgram, SkslType, SkslUniform,
};
use crate::lexer::Span;

#[derive(Clone, Debug)]
pub(super) struct TypedExpr {
    pub code: String,
    pub ty: SkslType,
    pub int_lit: bool,
}

impl TypedExpr {
    #[inline]
    pub fn new(code: String, ty: SkslType) -> Self {
        Self { code, ty, int_lit: false }
    }
}

pub(super) fn to_float_code(code: &str) -> String {
    let trimmed = code.trim_matches(|c| c == '(' || c == ')');
    if trimmed.parse::<i64>().is_ok() {
        format!("{trimmed}.0")
    } else {
        format!("f32({code})")
    }
}

pub(super) fn coerce_to(e: &TypedExpr, target: SkslType, span: Span) -> Result<String, SkslError> {
    if e.ty == target {
        Ok(e.code.clone())
    } else if e.int_lit && target == SkslType::FLOAT {
        Ok(to_float_code(&e.code))
    } else {
        Err(SkslError::at(span, format!("type mismatch: expected {target}, got {}", e.ty)))
    }
}

#[derive(Clone)]
pub(super) struct VarBinding {
    pub wgsl: String,
    pub ty: SkslType,
    pub mutable: bool,
    pub is_ptr: bool,
}

#[derive(Clone)]
pub(super) struct FnSig {
    pub name: String,
    pub wgsl_name: String,
    pub ret: SkslType,
    pub params: Vec<(SkslType, ParamQual)>,
}

pub(super) struct Emitter {
    options: SkslOptions,
    pub(super) uniforms: Vec<SkslUniform>,
    pub(super) uniform_idx: HashMap<String, usize>,
    children: Vec<SkslChild>,
    pub(super) child_idx: HashMap<String, usize>,
    globals: HashMap<String, VarBinding>,
    pub(super) fns: Vec<FnSig>,
    scopes: Vec<HashMap<String, VarBinding>>,
    pub(super) helpers: HelperFlags,
    body: String,
    pub(super) pending: Vec<String>,
    pub(super) allow_pending: bool,
    cur_ret: SkslType,
    loop_depth: usize,
    pub(super) depth: usize,
    tmp_id: u32,
    indent: usize,
}

impl Emitter {
    fn new(options: SkslOptions) -> Self {
        Self {
            options,
            uniforms: Vec::new(),
            uniform_idx: HashMap::new(),
            children: Vec::new(),
            child_idx: HashMap::new(),
            globals: HashMap::new(),
            fns: Vec::new(),
            scopes: Vec::new(),
            helpers: HelperFlags::default(),
            body: String::new(),
            pending: Vec::new(),
            allow_pending: false,
            cur_ret: SkslType::Void,
            loop_depth: 0,
            depth: 0,
            tmp_id: 0,
            indent: 0,
        }
    }

    fn check_out_len(&self, extra: usize) -> Result<(), SkslError> {
        if self.body.len().saturating_add(extra) > MAX_OUTPUT_BYTES {
            Err(SkslError::msg(format!("emitted WGSL exceeds {MAX_OUTPUT_BYTES}-byte limit")))
        } else {
            Ok(())
        }
    }

    fn push_line(&mut self, line: &str) -> Result<(), SkslError> {
        self.check_out_len(self.indent * 4 + line.len() + 1)?;
        for _ in 0..self.indent {
            self.body.push_str("    ");
        }
        self.body.push_str(line);
        self.body.push('\n');
        Ok(())
    }

    fn flush_pending(&mut self) -> Result<(), SkslError> {
        let items = std::mem::take(&mut self.pending);
        for line in items {
            self.push_line(&line)?;
        }
        Ok(())
    }

    pub(super) fn fresh(&mut self, prefix: &str) -> String {
        let id = self.tmp_id;
        self.tmp_id = self.tmp_id.saturating_add(1);
        format!("sksl_{prefix}_{id}")
    }

    pub(super) fn lookup_var(&self, name: &str) -> Option<&VarBinding> {
        for scope in self.scopes.iter().rev() {
            if let Some(b) = scope.get(name) {
                return Some(b);
            }
        }
        self.globals.get(name)
    }

    fn declare_local(&mut self, name: &str, b: VarBinding, span: Span) -> Result<(), SkslError> {
        let Some(scope) = self.scopes.last_mut() else {
            return Err(SkslError::at(span, "internal error: no active scope"));
        };
        if scope.contains_key(name) {
            return Err(SkslError::at(span, format!("duplicate local variable '{name}'")));
        }
        scope.insert(name.to_owned(), b);
        Ok(())
    }

    fn collect_decls(&mut self, program: &Program) -> Result<(u32, u32, String), SkslError> {
        let mut seen_names = HashSet::new();
        // First collect child shaders so their metadata sits contiguously after the fixed header.
        for d in &program.decls {
            if let Decl::ChildShader { name, span } = d {
                if !seen_names.insert(name.clone()) {
                    return Err(SkslError::at(*span, format!("duplicate declaration '{name}'")));
                }
                if self.children.len() >= MAX_CHILD_SHADERS {
                    return Err(SkslError::at(
                        *span,
                        format!("shader exceeds {MAX_CHILD_SHADERS} child-shader limit"),
                    ));
                }
                let index = self.children.len() as u32;
                let meta_offset = HEADER_BYTES + index * CHILD_META_BYTES;
                self.child_idx.insert(name.clone(), index as usize);
                self.children.push(SkslChild {
                    name: name.clone(),
                    index,
                    binding: 1 + index,
                    meta_offset,
                });
            }
        }
        let user_offset = HEADER_BYTES + (self.children.len() as u32) * CHILD_META_BYTES;
        let mut user_bytes = 0u32;
        for d in &program.decls {
            if let Decl::Uniform { name, ty, is_color, span } = d {
                if !seen_names.insert(name.clone()) {
                    return Err(SkslError::at(*span, format!("duplicate declaration '{name}'")));
                }
                if self.uniforms.len() >= MAX_UNIFORMS {
                    return Err(SkslError::at(*span, format!("shader exceeds {MAX_UNIFORMS}-uniform limit")));
                }
                let size = ty.uniform_bytes();
                if user_bytes.saturating_add(size) > MAX_UNIFORM_BYTES {
                    return Err(SkslError::at(*span, format!("uniforms exceed {MAX_UNIFORM_BYTES}-byte limit")));
                }
                let idx = self.uniforms.len();
                self.uniform_idx.insert(name.clone(), idx);
                self.uniforms.push(SkslUniform {
                    name: name.clone(),
                    ty: *ty,
                    is_color: *is_color,
                    offset: user_offset + user_bytes,
                    size,
                });
                user_bytes += size;
            }
        }
        // Count function names to mangle overloads cleanly.
        let mut fn_counts: HashMap<&str, usize> = HashMap::new();
        for d in &program.decls {
            if let Decl::Function(f) = d {
                *fn_counts.entry(f.name.as_str()).or_insert(0) += 1;
            }
        }
        let mut main_wgsl: Option<String> = None;
        for d in &program.decls {
            match d {
                Decl::GlobalVar { is_const, ty, name, span, .. } => {
                    if !seen_names.insert(name.clone()) {
                        return Err(SkslError::at(*span, format!("duplicate declaration '{name}'")));
                    }
                    self.globals.insert(
                        name.clone(),
                        VarBinding { wgsl: format!("sk_v_{name}"), ty: *ty, mutable: !is_const, is_ptr: false },
                    );
                }
                Decl::Function(f) => {
                    let params: Vec<(SkslType, ParamQual)> = f.params.iter().map(|p| (p.ty, p.qual)).collect();
                    if self.fns.iter().any(|s| {
                        s.name == f.name
                            && s.params.len() == params.len()
                            && s.params.iter().zip(&params).all(|(a, b)| a.0 == b.0)
                    }) {
                        return Err(SkslError::at(f.span, format!("duplicate function '{}'", f.name)));
                    }
                    let wgsl_name = if fn_counts.get(f.name.as_str()).copied().unwrap_or(0) > 1 {
                        format!("sk_f_{}_{}", f.name, self.fns.len())
                    } else {
                        format!("sk_f_{}", f.name)
                    };
                    if f.name == "main" {
                        if main_wgsl.is_some() {
                            return Err(SkslError::at(f.span, "duplicate 'main' entry point"));
                        }
                        if f.ret != SkslType::FLOAT4
                            || f.params.len() != 1
                            || f.params[0].ty != SkslType::FLOAT2
                            || matches!(f.params[0].qual, ParamQual::Out | ParamQual::InOut)
                        {
                            return Err(SkslError::at(
                                f.span,
                                "entry point must have signature 'half4 main(float2 fragCoord)' (or float4/vec4, half2/vec2)",
                            ));
                        }
                        main_wgsl = Some(wgsl_name.clone());
                    }
                    self.fns.push(FnSig { name: f.name.clone(), wgsl_name, ret: f.ret, params });
                }
                Decl::Uniform { .. } | Decl::ChildShader { .. } => {}
            }
        }
        let Some(main_name) = main_wgsl else {
            return Err(SkslError::msg("missing 'half4 main(float2 fragCoord)' entry point"));
        };
        Ok((user_offset, user_offset + user_bytes, main_name))
    }

    fn emit_globals(&mut self, program: &Program) -> Result<(), SkslError> {
        self.allow_pending = false;
        for d in &program.decls {
            if let Decl::GlobalVar { is_const, ty, name, init, span } = d {
                let wgsl_name = format!("sk_v_{name}");
                let ty_s = ty.wgsl_name();
                if let Some(expr) = init {
                    let v = self.emit_expr(expr)?;
                    let rhs = coerce_to(&v, *ty, *span)?;
                    if *is_const {
                        self.push_line(&format!("const {wgsl_name}: {ty_s} = {rhs};"))?;
                    } else {
                        self.push_line(&format!("var<private> {wgsl_name}: {ty_s} = {rhs};"))?;
                    }
                } else {
                    self.push_line(&format!("var<private> {wgsl_name}: {ty_s};"))?;
                }
            }
        }
        if !self.globals.is_empty() {
            self.body.push('\n');
        }
        Ok(())
    }

    fn emit_fn(&mut self, f: &FnDecl, wgsl_name: &str) -> Result<(), SkslError> {
        self.cur_ret = f.ret;
        self.scopes.clear();
        self.scopes.push(HashMap::new());
        let mut hdr = format!("fn {wgsl_name}(");
        for (i, p) in f.params.iter().enumerate() {
            if i > 0 {
                hdr.push_str(", ");
            }
            let ty_s = p.ty.wgsl_name();
            if matches!(p.qual, ParamQual::Out | ParamQual::InOut) {
                write!(hdr, "sk_v_{}: ptr<function, {ty_s}>", p.name).ok();
            } else {
                write!(hdr, "sk_p_{i}: {ty_s}").ok();
            }
        }
        hdr.push(')');
        if f.ret != SkslType::Void {
            write!(hdr, " -> {}", f.ret.wgsl_name()).ok();
        }
        hdr.push_str(" {");
        self.push_line(&hdr)?;
        self.indent += 1;
        for (i, p) in f.params.iter().enumerate() {
            let is_ptr = matches!(p.qual, ParamQual::Out | ParamQual::InOut);
            let wgsl = format!("sk_v_{}", p.name);
            if !is_ptr {
                let kw = if p.qual == ParamQual::Const { "let" } else { "var" };
                self.push_line(&format!("{kw} {wgsl}: {} = sk_p_{i};", p.ty.wgsl_name()))?;
            }
            self.declare_local(
                &p.name,
                VarBinding { wgsl, ty: p.ty, mutable: p.qual != ParamQual::Const, is_ptr },
                p.span,
            )?;
        }
        self.allow_pending = true;
        for s in &f.body {
            self.emit_stmt(s)?;
        }
        self.allow_pending = false;
        self.indent -= 1;
        self.push_line("}\n")?;
        self.scopes.pop();
        Ok(())
    }

    fn emit_var_items(&mut self, is_const: bool, ty: SkslType, items: &[VarItem]) -> Result<(), SkslError> {
        let ty_s = ty.wgsl_name();
        for item in items {
            let wgsl = format!("sk_v_{}", item.name);
            if let Some(init) = &item.init {
                let v = self.emit_expr(init)?;
                let rhs = coerce_to(&v, ty, item.span)?;
                self.flush_pending()?;
                let kw = if is_const { "let" } else { "var" };
                self.push_line(&format!("{kw} {wgsl}: {ty_s} = {rhs};"))?;
            } else {
                self.push_line(&format!("var {wgsl}: {ty_s};"))?;
            }
            self.declare_local(
                &item.name,
                VarBinding { wgsl, ty, mutable: !is_const, is_ptr: false },
                item.span,
            )?;
        }
        Ok(())
    }

    fn emit_braced(&mut self, stmt: &Stmt) -> Result<(), SkslError> {
        self.scopes.push(HashMap::new());
        match stmt {
            Stmt::Block(stmts) => {
                for s in stmts {
                    self.emit_stmt(s)?;
                }
            }
            other => self.emit_stmt(other)?,
        }
        self.scopes.pop();
        Ok(())
    }

    fn emit_stmt(&mut self, stmt: &Stmt) -> Result<(), SkslError> {
        if self.depth >= MAX_NESTING_DEPTH {
            return Err(SkslError::msg(format!("nesting depth exceeds limit of {MAX_NESTING_DEPTH}")));
        }
        self.depth += 1;
        let res = self.emit_stmt_inner(stmt);
        self.depth -= 1;
        res
    }

    fn emit_stmt_inner(&mut self, stmt: &Stmt) -> Result<(), SkslError> {
        match stmt {
            Stmt::Empty => Ok(()),
            Stmt::Block(stmts) => {
                self.push_line("{")?;
                self.indent += 1;
                self.scopes.push(HashMap::new());
                for s in stmts {
                    self.emit_stmt(s)?;
                }
                self.scopes.pop();
                self.indent -= 1;
                self.push_line("}")
            }
            Stmt::VarDecl { is_const, ty, items } => self.emit_var_items(*is_const, *ty, items),
            Stmt::Expr(e) => self.emit_stmt_expr(e),
            Stmt::If { cond, then_branch, else_branch, span } => {
                let c = self.emit_expr(cond)?;
                let cs = coerce_to(&c, SkslType::BOOL, *span)?;
                self.flush_pending()?;
                self.push_line(&format!("if ({cs}) {{"))?;
                self.indent += 1;
                self.emit_braced(then_branch)?;
                self.indent -= 1;
                if let Some(eb) = else_branch {
                    self.push_line("} else {")?;
                    self.indent += 1;
                    self.emit_braced(eb)?;
                    self.indent -= 1;
                }
                self.push_line("}")
            }
            Stmt::For { init, cond, update, body, span } => {
                self.push_line("{")?;
                self.indent += 1;
                self.scopes.push(HashMap::new());
                match init {
                    ForInit::None => {}
                    ForInit::VarDecl { is_const, ty, items } => self.emit_var_items(*is_const, *ty, items)?,
                    ForInit::Expr(e) => self.emit_stmt_expr(e)?,
                }
                let guard = self.options.max_loop_iterations.map(|_| self.fresh("g"));
                if let Some(g) = &guard {
                    self.push_line(&format!("var {g}: u32 = 0u;"))?;
                }
                let prev_allow = self.allow_pending;
                self.allow_pending = false;
                let cond_s = match cond {
                    Some(c) => {
                        let cv = self.emit_expr(c)?;
                        coerce_to(&cv, SkslType::BOOL, *span)?
                    }
                    None => "true".to_owned(),
                };
                let upd_inline = match update {
                    Some(u) => self.try_inline_update(u)?,
                    None => Some(String::new()),
                };
                self.allow_pending = prev_allow;
                if let Some(upd_s) = upd_inline {
                    self.push_line(&format!("for (; {cond_s}; {upd_s}) {{"))?;
                    self.indent += 1;
                    if let (Some(g), Some(lim)) = (&guard, self.options.max_loop_iterations) {
                        self.push_line(&format!("if ({g} >= {lim}u) {{ break; }}"))?;
                        self.push_line(&format!("{g} = {g} + 1u;"))?;
                    }
                    self.loop_depth += 1;
                    self.emit_braced(body)?;
                    self.loop_depth -= 1;
                    self.indent -= 1;
                    self.push_line("}")?;
                } else {
                    self.push_line("loop {")?;
                    self.indent += 1;
                    self.push_line(&format!("if (!({cond_s})) {{ break; }}"))?;
                    if let (Some(g), Some(lim)) = (&guard, self.options.max_loop_iterations) {
                        self.push_line(&format!("if ({g} >= {lim}u) {{ break; }}"))?;
                        self.push_line(&format!("{g} = {g} + 1u;"))?;
                    }
                    self.loop_depth += 1;
                    self.emit_braced(body)?;
                    self.loop_depth -= 1;
                    if let Some(u) = update {
                        self.push_line("continuing {")?;
                        self.indent += 1;
                        self.emit_stmt_expr(u)?;
                        self.indent -= 1;
                        self.push_line("}")?;
                    }
                    self.indent -= 1;
                    self.push_line("}")?;
                }
                self.scopes.pop();
                self.indent -= 1;
                self.push_line("}")
            }
            Stmt::While { cond, body, span } => {
                self.push_line("{")?;
                self.indent += 1;
                let guard = self.options.max_loop_iterations.map(|_| self.fresh("g"));
                if let Some(g) = &guard {
                    self.push_line(&format!("var {g}: u32 = 0u;"))?;
                }
                let prev_allow = self.allow_pending;
                self.allow_pending = false;
                let cv = self.emit_expr(cond)?;
                let cs = coerce_to(&cv, SkslType::BOOL, *span)?;
                self.allow_pending = prev_allow;
                self.push_line(&format!("while ({cs}) {{"))?;
                self.indent += 1;
                if let (Some(g), Some(lim)) = (&guard, self.options.max_loop_iterations) {
                    self.push_line(&format!("if ({g} >= {lim}u) {{ break; }}"))?;
                    self.push_line(&format!("{g} = {g} + 1u;"))?;
                }
                self.loop_depth += 1;
                self.emit_braced(body)?;
                self.loop_depth -= 1;
                self.indent -= 1;
                self.push_line("}")?;
                self.indent -= 1;
                self.push_line("}")
            }
            Stmt::DoWhile { body, cond, span } => {
                self.push_line("{")?;
                self.indent += 1;
                let first = self.fresh("first");
                self.push_line(&format!("var {first}: bool = true;"))?;
                let guard = self.options.max_loop_iterations.map(|_| self.fresh("g"));
                if let Some(g) = &guard {
                    self.push_line(&format!("var {g}: u32 = 0u;"))?;
                }
                let prev_allow = self.allow_pending;
                self.allow_pending = false;
                let cv = self.emit_expr(cond)?;
                let cs = coerce_to(&cv, SkslType::BOOL, *span)?;
                self.allow_pending = prev_allow;
                self.push_line(&format!("while ({first} || ({cs})) {{"))?;
                self.indent += 1;
                self.push_line(&format!("{first} = false;"))?;
                if let (Some(g), Some(lim)) = (&guard, self.options.max_loop_iterations) {
                    self.push_line(&format!("if ({g} >= {lim}u) {{ break; }}"))?;
                    self.push_line(&format!("{g} = {g} + 1u;"))?;
                }
                self.loop_depth += 1;
                self.emit_braced(body)?;
                self.loop_depth -= 1;
                self.indent -= 1;
                self.push_line("}")?;
                self.indent -= 1;
                self.push_line("}")
            }
            Stmt::Return { value, span } => match (value, self.cur_ret) {
                (None, SkslType::Void) => self.push_line("return;"),
                (None, _) => Err(SkslError::at(*span, "non-void function must return a value")),
                (Some(_), SkslType::Void) => Err(SkslError::at(*span, "void function cannot return a value")),
                (Some(e), ret) => {
                    let v = self.emit_expr(e)?;
                    let rs = coerce_to(&v, ret, *span)?;
                    self.flush_pending()?;
                    self.push_line(&format!("return {rs};"))
                }
            },
            Stmt::Break(span) => {
                if self.loop_depth == 0 {
                    return Err(SkslError::at(*span, "'break' outside of loop"));
                }
                self.push_line("break;")
            }
            Stmt::Continue(span) => {
                if self.loop_depth == 0 {
                    return Err(SkslError::at(*span, "'continue' outside of loop"));
                }
                self.push_line("continue;")
            }
            Stmt::Discard(_) => self.push_line("discard;"),
        }
    }

    fn try_inline_update(&mut self, e: &Expr) -> Result<Option<String>, SkslError> {
        match &e.kind {
            ExprKind::Unary { op: op @ (UnOp::PreInc | UnOp::PreDec), expr } => {
                let (lhs, ty) = self.emit_lvalue(expr)?;
                let step = inc_step(ty, e.span)?;
                let sym = if *op == UnOp::PreInc { "+" } else { "-" };
                Ok(Some(format!("{lhs} = {lhs} {sym} {step}")))
            }
            ExprKind::Postfix { op, expr } => {
                let (lhs, ty) = self.emit_lvalue(expr)?;
                let step = inc_step(ty, e.span)?;
                let sym = if *op == PostOp::Inc { "+" } else { "-" };
                Ok(Some(format!("{lhs} = {lhs} {sym} {step}")))
            }
            ExprKind::Assign { op, lhs, rhs } => {
                if is_multi_swizzle(lhs) {
                    return Ok(None);
                }
                let (lc, lt) = self.emit_lvalue(lhs)?;
                let rv = self.emit_expr(rhs)?;
                let val = self.compute_assign_rhs(*op, &lc, lt, &rv, e.span)?;
                Ok(Some(format!("{lc} = {val}")))
            }
            _ => Ok(None),
        }
    }

    fn emit_stmt_expr(&mut self, e: &Expr) -> Result<(), SkslError> {
        match &e.kind {
            ExprKind::Unary { op: op @ (UnOp::PreInc | UnOp::PreDec), expr } => {
                let (lhs, ty) = self.emit_lvalue(expr)?;
                let step = inc_step(ty, e.span)?;
                let sym = if *op == UnOp::PreInc { "+" } else { "-" };
                self.flush_pending()?;
                self.push_line(&format!("{lhs} = {lhs} {sym} {step};"))
            }
            ExprKind::Postfix { op, expr } => {
                let (lhs, ty) = self.emit_lvalue(expr)?;
                let step = inc_step(ty, e.span)?;
                let sym = if *op == PostOp::Inc { "+" } else { "-" };
                self.flush_pending()?;
                self.push_line(&format!("{lhs} = {lhs} {sym} {step};"))
            }
            ExprKind::Assign { op, lhs, rhs } => {
                if let ExprKind::Member { base, field } = &lhs.kind {
                    if field.len() > 1 {
                        let (bc, bt) = self.emit_lvalue(base)?;
                        let (sw, st) = normalize_swizzle(bt, field, lhs.span)?;
                        // Reject duplicate lanes in swizzle LHS (e.g. `v.xx = ...`).
                        let bytes = sw.as_bytes();
                        for i in 0..bytes.len() {
                            if bytes[i + 1..].contains(&bytes[i]) {
                                return Err(SkslError::at(lhs.span, format!("duplicate component in swizzle assignment '.{field}'")));
                            }
                        }
                        let rv = self.emit_expr(rhs)?;
                        let cur = format!("{bc}.{sw}");
                        let val = self.compute_assign_rhs(*op, &cur, st, &rv, e.span)?;
                        self.flush_pending()?;
                        let tmp = self.fresh("sw");
                        self.push_line(&format!("let {tmp}: {} = {val};", st.wgsl_name()))?;
                        const LANES: [char; 4] = ['x', 'y', 'z', 'w'];
                        for (i, ch) in sw.chars().enumerate() {
                            self.push_line(&format!("{bc}.{ch} = {tmp}.{};", LANES[i]))?;
                        }
                        return Ok(());
                    }
                }
                let (lc, lt) = self.emit_lvalue(lhs)?;
                let rv = self.emit_expr(rhs)?;
                let val = self.compute_assign_rhs(*op, &lc, lt, &rv, e.span)?;
                self.flush_pending()?;
                self.push_line(&format!("{lc} = {val};"))
            }
            _ => {
                let v = self.emit_expr(e)?;
                self.flush_pending()?;
                if v.ty == SkslType::Void {
                    self.push_line(&format!("{};", v.code))
                } else {
                    self.push_line(&format!("_ = {};", v.code))
                }
            }
        }
    }

    fn compute_assign_rhs(
        &self,
        op: AssignOp,
        lc: &str,
        lt: SkslType,
        rv: &TypedExpr,
        span: Span,
    ) -> Result<String, SkslError> {
        match op.bin_op() {
            None => coerce_to(rv, lt, span),
            Some(bop) => {
                let lv = TypedExpr::new(lc.to_owned(), lt);
                let combined = emit_binary(bop, &lv, rv, span)?;
                coerce_to(&combined, lt, span)
            }
        }
    }

}

pub(super) fn emit_program(program: &Program, options: &SkslOptions) -> Result<SkslProgram, SkslError> {
    let mut em = Emitter::new(*options);
    let (user_uniform_offset, uniform_buffer_bytes, main_wgsl) = em.collect_decls(program)?;
    em.emit_globals(program)?;
    let mut fn_i = 0usize;
    for d in &program.decls {
        if let Decl::Function(f) = d {
            let wgsl_name = em.fns[fn_i].wgsl_name.clone();
            fn_i += 1;
            em.emit_fn(f, &wgsl_name)?;
        }
    }
    let mut wgsl = String::with_capacity(em.body.len() + 1024);
    emit_bindings(&mut wgsl, &em.children, &em.uniforms);
    emit_helpers(&mut wgsl, &em.helpers);
    wgsl.push_str(&em.body);
    emit_entry_points(&mut wgsl, &main_wgsl);
    if wgsl.len() > MAX_OUTPUT_BYTES {
        return Err(SkslError::msg(format!("emitted WGSL exceeds {MAX_OUTPUT_BYTES}-byte limit")));
    }
    Ok(SkslProgram {
        wgsl,
        uniforms: em.uniforms,
        children: em.children,
        uniform_buffer_bytes,
        user_uniform_offset,
        entry_vertex: "vs",
        entry_fragment: "fs",
    })
}
