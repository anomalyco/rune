//! Compact WGSL abstract syntax tree produced by `parser` and consumed by `check`, `msl`,
//! `hlsl`, and `spv`.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::lexer::Span;

#[derive(Clone, Debug, Default)]
pub struct Module {
    pub enables: Vec<String>,
    pub aliases: Vec<AliasDecl>,
    pub structs: Vec<StructDecl>,
    pub consts: Vec<ConstDecl>,
    pub overrides: Vec<OverrideDecl>,
    pub globals: Vec<GlobalVarDecl>,
    pub functions: Vec<FnDecl>,
}

#[derive(Clone, Debug)]
pub struct Attribute {
    pub name: String,
    pub args: Vec<AttrArg>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum AttrArg {
    Ident(String),
    Expr(Expr),
}

#[derive(Clone, Debug)]
pub struct AliasDecl {
    pub name: String,
    pub ty: TypeExpr,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct StructDecl {
    pub name: String,
    pub fields: Vec<StructField>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct StructField {
    pub attrs: Vec<Attribute>,
    pub name: String,
    pub ty: TypeExpr,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct ConstDecl {
    pub name: String,
    pub ty: Option<TypeExpr>,
    pub init: Expr,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct OverrideDecl {
    pub attrs: Vec<Attribute>,
    pub name: String,
    pub ty: Option<TypeExpr>,
    pub init: Option<Expr>,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AddressSpace {
    Function,
    Private,
    Workgroup,
    Uniform,
    Storage,
    Immediate,
    Handle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AccessMode {
    Read,
    Write,
    ReadWrite,
}

#[derive(Clone, Debug)]
pub struct GlobalVarDecl {
    pub attrs: Vec<Attribute>,
    pub space: AddressSpace,
    pub access: Option<AccessMode>,
    pub name: String,
    pub ty: Option<TypeExpr>,
    pub init: Option<Expr>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct FnDecl {
    pub attrs: Vec<Attribute>,
    pub name: String,
    pub params: Vec<FnParam>,
    pub return_attrs: Vec<Attribute>,
    pub return_ty: Option<TypeExpr>,
    pub body: Vec<Stmt>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct FnParam {
    pub attrs: Vec<Attribute>,
    pub name: String,
    pub ty: TypeExpr,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TypeExpr {
    Named(String),
    Template {
        name: String,
        args: Vec<TemplateArg>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum TemplateArg {
    Type(TypeExpr),
    Expr(Expr),
}

#[derive(Clone, Debug)]
pub enum Stmt {
    Block(Vec<Stmt>),
    Let {
        name: String,
        ty: Option<TypeExpr>,
        init: Expr,
        span: Span,
    },
    Const {
        name: String,
        ty: Option<TypeExpr>,
        init: Expr,
        span: Span,
    },
    Var {
        name: String,
        ty: Option<TypeExpr>,
        init: Option<Expr>,
        span: Span,
    },
    Assign {
        lhs: Expr,
        op: AssignOp,
        rhs: Expr,
        span: Span,
    },
    PhonyAssign {
        rhs: Expr,
        span: Span,
    },
    IncrDecr {
        lhs: Expr,
        incr: bool,
        span: Span,
    },
    Return {
        value: Option<Expr>,
        span: Span,
    },
    If {
        cond: Expr,
        then_body: Vec<Stmt>,
        else_body: Option<Vec<Stmt>>,
        span: Span,
    },
    For {
        init: Option<Box<Stmt>>,
        cond: Option<Expr>,
        update: Option<Box<Stmt>>,
        body: Vec<Stmt>,
        span: Span,
    },
    While {
        cond: Expr,
        body: Vec<Stmt>,
        span: Span,
    },
    Loop {
        body: Vec<Stmt>,
        continuing: Option<Vec<Stmt>>,
        span: Span,
    },
    Switch {
        selector: Expr,
        cases: Vec<SwitchCase>,
        span: Span,
    },
    Break(Span),
    Continue(Span),
    Discard(Span),
    Expr(Expr),
}

#[derive(Clone, Debug)]
pub struct SwitchCase {
    pub selectors: Vec<Expr>,
    pub is_default: bool,
    pub body: Vec<Stmt>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
    BitNot,
    AddrOf,
    Deref,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    LogAnd,
    LogOr,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Literal {
    Bool(bool),
    Int(i64, Option<char>),
    Float(f64, Option<char>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Lit(Literal),
    Ident(String),
    Unary {
        op: UnOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Member {
        base: Box<Expr>,
        field: String,
    },
    Index {
        base: Box<Expr>,
        index: Box<Expr>,
    },
    Call {
        callee: String,
        template_args: Vec<TemplateArg>,
        args: Vec<Expr>,
    },
}

enum AstWork<'a> {
    Stmt(&'a Stmt),
    Expr(&'a Expr),
    Type(&'a TypeExpr),
    TemplateArg(&'a TemplateArg),
    AttrArg(&'a AttrArg),
}

fn push_attrs<'a>(stack: &mut Vec<AstWork<'a>>, attrs: &'a [Attribute]) {
    for attr in attrs.iter().rev() {
        stack.extend(attr.args.iter().rev().map(AstWork::AttrArg));
    }
}

/// Walks `stack` in left-to-right pre-order (children are pushed in reverse), returning `true`
/// immediately when `on_call` requests an early stop.
fn visit_ast_calls<'a, F>(stack: &mut Vec<AstWork<'a>>, mut on_call: F) -> bool
where
    F: FnMut(&'a str) -> bool,
{
    while let Some(item) = stack.pop() {
        match item {
            AstWork::Stmt(stmt) => match stmt {
                Stmt::Block(body) => stack.extend(body.iter().rev().map(AstWork::Stmt)),
                Stmt::Let { ty, init, .. } | Stmt::Const { ty, init, .. } => {
                    stack.push(AstWork::Expr(init));
                    if let Some(t) = ty {
                        stack.push(AstWork::Type(t));
                    }
                }
                Stmt::Var { ty, init, .. } => {
                    if let Some(e) = init {
                        stack.push(AstWork::Expr(e));
                    }
                    if let Some(t) = ty {
                        stack.push(AstWork::Type(t));
                    }
                }
                Stmt::Assign { lhs, rhs, .. } => {
                    stack.push(AstWork::Expr(rhs));
                    stack.push(AstWork::Expr(lhs));
                }
                Stmt::PhonyAssign { rhs, .. } | Stmt::Expr(rhs) => {
                    stack.push(AstWork::Expr(rhs));
                }
                Stmt::IncrDecr { lhs, .. } => {
                    stack.push(AstWork::Expr(lhs));
                }
                Stmt::Return { value, .. } => {
                    if let Some(e) = value {
                        stack.push(AstWork::Expr(e));
                    }
                }
                Stmt::If { cond, then_body, else_body, .. } => {
                    if let Some(eb) = else_body {
                        stack.extend(eb.iter().rev().map(AstWork::Stmt));
                    }
                    stack.extend(then_body.iter().rev().map(AstWork::Stmt));
                    stack.push(AstWork::Expr(cond));
                }
                Stmt::For { init, cond, update, body, .. } => {
                    stack.extend(body.iter().rev().map(AstWork::Stmt));
                    if let Some(u) = update {
                        stack.push(AstWork::Stmt(u));
                    }
                    if let Some(c) = cond {
                        stack.push(AstWork::Expr(c));
                    }
                    if let Some(i) = init {
                        stack.push(AstWork::Stmt(i));
                    }
                }
                Stmt::While { cond, body, .. } => {
                    stack.extend(body.iter().rev().map(AstWork::Stmt));
                    stack.push(AstWork::Expr(cond));
                }
                Stmt::Loop { body, continuing, .. } => {
                    if let Some(cont) = continuing {
                        stack.extend(cont.iter().rev().map(AstWork::Stmt));
                    }
                    stack.extend(body.iter().rev().map(AstWork::Stmt));
                }
                Stmt::Switch { selector, cases, .. } => {
                    for case in cases.iter().rev() {
                        stack.extend(case.body.iter().rev().map(AstWork::Stmt));
                        stack.extend(case.selectors.iter().rev().map(AstWork::Expr));
                    }
                    stack.push(AstWork::Expr(selector));
                }
                Stmt::Break(_) | Stmt::Continue(_) | Stmt::Discard(_) => {}
            },
            AstWork::Expr(expr) => match expr {
                Expr::Lit(_) | Expr::Ident(_) => {}
                Expr::Unary { expr, .. } | Expr::Member { base: expr, .. } => {
                    stack.push(AstWork::Expr(expr));
                }
                Expr::Binary { left, right, .. } => {
                    stack.push(AstWork::Expr(right));
                    stack.push(AstWork::Expr(left));
                }
                Expr::Index { base, index } => {
                    stack.push(AstWork::Expr(index));
                    stack.push(AstWork::Expr(base));
                }
                Expr::Call { callee, template_args, args } => {
                    if on_call(callee.as_str()) {
                        return true;
                    }
                    stack.extend(args.iter().rev().map(AstWork::Expr));
                    stack.extend(template_args.iter().rev().map(AstWork::TemplateArg));
                }
            },
            AstWork::Type(ty) => match ty {
                TypeExpr::Named(_) => {}
                TypeExpr::Template { args, .. } => {
                    stack.extend(args.iter().rev().map(AstWork::TemplateArg));
                }
            },
            AstWork::TemplateArg(arg) => match arg {
                TemplateArg::Type(ty) => stack.push(AstWork::Type(ty)),
                TemplateArg::Expr(expr) => stack.push(AstWork::Expr(expr)),
            },
            AstWork::AttrArg(arg) => match arg {
                AttrArg::Ident(_) => {}
                AttrArg::Expr(expr) => stack.push(AstWork::Expr(expr)),
            },
        }
    }
    false
}

/// Returns `true` if any expression in `module` (including template and attribute arguments)
/// invokes a function named `callee`.
#[cfg_attr(not(any(feature = "hlsl", feature = "msl")), allow(dead_code))]
pub(crate) fn module_calls_builtin(module: &Module, callee: &str) -> bool {
    let mut stack = Vec::new();
    for f in module.functions.iter().rev() {
        stack.extend(f.body.iter().rev().map(AstWork::Stmt));
        if let Some(rt) = &f.return_ty {
            stack.push(AstWork::Type(rt));
        }
        push_attrs(&mut stack, &f.return_attrs);
        for p in f.params.iter().rev() {
            stack.push(AstWork::Type(&p.ty));
            push_attrs(&mut stack, &p.attrs);
        }
        push_attrs(&mut stack, &f.attrs);
    }
    for g in module.globals.iter().rev() {
        if let Some(init) = &g.init {
            stack.push(AstWork::Expr(init));
        }
        if let Some(ty) = &g.ty {
            stack.push(AstWork::Type(ty));
        }
        push_attrs(&mut stack, &g.attrs);
    }
    for o in module.overrides.iter().rev() {
        if let Some(init) = &o.init {
            stack.push(AstWork::Expr(init));
        }
        if let Some(ty) = &o.ty {
            stack.push(AstWork::Type(ty));
        }
        push_attrs(&mut stack, &o.attrs);
    }
    for c in module.consts.iter().rev() {
        stack.push(AstWork::Expr(&c.init));
        if let Some(ty) = &c.ty {
            stack.push(AstWork::Type(ty));
        }
    }
    for s in module.structs.iter().rev() {
        for field in s.fields.iter().rev() {
            stack.push(AstWork::Type(&field.ty));
            push_attrs(&mut stack, &field.attrs);
        }
    }
    for a in module.aliases.iter().rev() {
        stack.push(AstWork::Type(&a.ty));
    }
    visit_ast_calls(&mut stack, |name| name == callee)
}

/// Returns `true` if `f` carries a `@vertex`, `@fragment`, or `@compute` attribute.
pub(crate) fn is_entry_point_fn(f: &FnDecl) -> bool {
    f.attrs.iter().any(|a| matches!(a.name.as_str(), "vertex" | "fragment" | "compute"))
}

/// Appends every callee identifier appearing inside `stmts` in left-to-right pre-order.
#[cfg_attr(not(any(feature = "hlsl", feature = "msl", feature = "spv")), allow(dead_code))]
pub(crate) fn collect_fn_calls<'a>(stmts: &'a [Stmt], out: &mut Vec<&'a str>) {
    let mut stack: Vec<AstWork<'a>> = stmts.iter().rev().map(AstWork::Stmt).collect();
    visit_ast_calls(&mut stack, |name| {
        out.push(name);
        false
    });
}

/// Returns non-entry helper functions ordered so every callee precedes every caller,
/// preserving deterministic declaration order for independent functions (and terminating on cycles).
#[cfg_attr(not(any(feature = "msl", feature = "spv")), allow(dead_code))]
pub(crate) fn topo_sorted_helpers(functions: &[FnDecl]) -> Vec<&FnDecl> {
    let by_name: HashMap<&str, &FnDecl> = functions
        .iter()
        .filter(|f| !is_entry_point_fn(f))
        .map(|f| (f.name.as_str(), f))
        .collect();
    let mut visited: HashSet<&str> = HashSet::with_capacity(by_name.len());
    let mut order: Vec<&FnDecl> = Vec::with_capacity(by_name.len());
    let mut stack: Vec<(&FnDecl, bool)> = Vec::new();
    let mut calls: Vec<&str> = Vec::new();
    for f in functions {
        if is_entry_point_fn(f) || visited.contains(f.name.as_str()) {
            continue;
        }
        stack.push((f, false));
        while let Some((cur, done)) = stack.pop() {
            if done {
                order.push(cur);
                continue;
            }
            if !visited.insert(cur.name.as_str()) {
                continue;
            }
            stack.push((cur, true));
            calls.clear();
            collect_fn_calls(&cur.body, &mut calls);
            for &callee in calls.iter().rev() {
                if let Some(&dep) = by_name.get(callee)
                    && !visited.contains(callee)
                {
                    stack.push((dep, false));
                }
            }
        }
    }
    order
}