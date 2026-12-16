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

/// Returns `true` if any expression in `module` invokes a function named `callee`.
pub(crate) fn module_calls_builtin(module: &Module, callee: &str) -> bool {
    module.consts.iter().any(|c| expr_calls_builtin(&c.init, callee))
        || module
            .overrides
            .iter()
            .any(|o| o.init.as_ref().is_some_and(|e| expr_calls_builtin(e, callee)))
        || module
            .globals
            .iter()
            .any(|g| g.init.as_ref().is_some_and(|e| expr_calls_builtin(e, callee)))
        || module
            .functions
            .iter()
            .any(|f| f.body.iter().any(|s| stmt_calls_builtin(s, callee)))
}

fn stmt_calls_builtin(stmt: &Stmt, callee: &str) -> bool {
    match stmt {
        Stmt::Block(stmts) => stmts.iter().any(|s| stmt_calls_builtin(s, callee)),
        Stmt::Let { init, .. } | Stmt::Const { init, .. } => expr_calls_builtin(init, callee),
        Stmt::Var { init, .. } => init.as_ref().is_some_and(|e| expr_calls_builtin(e, callee)),
        Stmt::Assign { lhs, rhs, .. } => {
            expr_calls_builtin(lhs, callee) || expr_calls_builtin(rhs, callee)
        }
        Stmt::PhonyAssign { rhs, .. } | Stmt::Expr(rhs) => expr_calls_builtin(rhs, callee),
        Stmt::IncrDecr { lhs, .. } => expr_calls_builtin(lhs, callee),
        Stmt::Return { value, .. } => value.as_ref().is_some_and(|e| expr_calls_builtin(e, callee)),
        Stmt::If { cond, then_body, else_body, .. } => {
            expr_calls_builtin(cond, callee)
                || then_body.iter().any(|s| stmt_calls_builtin(s, callee))
                || else_body
                    .as_ref()
                    .is_some_and(|b| b.iter().any(|s| stmt_calls_builtin(s, callee)))
        }
        Stmt::For { init, cond, update, body, .. } => {
            init.as_deref().is_some_and(|s| stmt_calls_builtin(s, callee))
                || cond.as_ref().is_some_and(|e| expr_calls_builtin(e, callee))
                || update.as_deref().is_some_and(|s| stmt_calls_builtin(s, callee))
                || body.iter().any(|s| stmt_calls_builtin(s, callee))
        }
        Stmt::While { cond, body, .. } => {
            expr_calls_builtin(cond, callee) || body.iter().any(|s| stmt_calls_builtin(s, callee))
        }
        Stmt::Loop { body, continuing, .. } => {
            body.iter().any(|s| stmt_calls_builtin(s, callee))
                || continuing
                    .as_ref()
                    .is_some_and(|b| b.iter().any(|s| stmt_calls_builtin(s, callee)))
        }
        Stmt::Switch { selector, cases, .. } => {
            expr_calls_builtin(selector, callee)
                || cases.iter().any(|c| {
                    c.selectors.iter().any(|e| expr_calls_builtin(e, callee))
                        || c.body.iter().any(|s| stmt_calls_builtin(s, callee))
                })
        }
        Stmt::Break(_) | Stmt::Continue(_) | Stmt::Discard(_) => false,
    }
}

fn expr_calls_builtin(expr: &Expr, callee: &str) -> bool {
    match expr {
        Expr::Lit(_) | Expr::Ident(_) => false,
        Expr::Unary { expr, .. } => expr_calls_builtin(expr, callee),
        Expr::Binary { left, right, .. } => {
            expr_calls_builtin(left, callee) || expr_calls_builtin(right, callee)
        }
        Expr::Member { base, .. } => expr_calls_builtin(base, callee),
        Expr::Index { base, index } => {
            expr_calls_builtin(base, callee) || expr_calls_builtin(index, callee)
        }
        Expr::Call { callee: name, args, .. } => {
            name == callee || args.iter().any(|a| expr_calls_builtin(a, callee))
        }
    }
}

/// Returns `true` if `f` carries a `@vertex`, `@fragment`, or `@compute` attribute.
pub(crate) fn is_entry_point_fn(f: &FnDecl) -> bool {
    f.attrs.iter().any(|a| matches!(a.name.as_str(), "vertex" | "fragment" | "compute"))
}

/// Appends every callee identifier appearing inside `stmts` in deterministic traversal order.
pub(crate) fn collect_fn_calls<'a>(stmts: &'a [Stmt], out: &mut Vec<&'a str>) {
    for stmt in stmts {
        match stmt {
            Stmt::Block(body) => collect_fn_calls(body, out),
            Stmt::Let { init, .. } | Stmt::Const { init, .. } => collect_expr_calls(init, out),
            Stmt::Var { init, .. } => {
                if let Some(e) = init {
                    collect_expr_calls(e, out);
                }
            }
            Stmt::Assign { lhs, rhs, .. } => {
                collect_expr_calls(lhs, out);
                collect_expr_calls(rhs, out);
            }
            Stmt::PhonyAssign { rhs, .. } | Stmt::Expr(rhs) => collect_expr_calls(rhs, out),
            Stmt::IncrDecr { lhs, .. } => collect_expr_calls(lhs, out),
            Stmt::Return { value, .. } => {
                if let Some(e) = value {
                    collect_expr_calls(e, out);
                }
            }
            Stmt::If { cond, then_body, else_body, .. } => {
                collect_expr_calls(cond, out);
                collect_fn_calls(then_body, out);
                if let Some(eb) = else_body {
                    collect_fn_calls(eb, out);
                }
            }
            Stmt::For { init, cond, update, body, .. } => {
                if let Some(i) = init {
                    collect_fn_calls(std::slice::from_ref(i.as_ref()), out);
                }
                if let Some(c) = cond {
                    collect_expr_calls(c, out);
                }
                if let Some(u) = update {
                    collect_fn_calls(std::slice::from_ref(u.as_ref()), out);
                }
                collect_fn_calls(body, out);
            }
            Stmt::While { cond, body, .. } => {
                collect_expr_calls(cond, out);
                collect_fn_calls(body, out);
            }
            Stmt::Loop { body, continuing, .. } => {
                collect_fn_calls(body, out);
                if let Some(cont) = continuing {
                    collect_fn_calls(cont, out);
                }
            }
            Stmt::Switch { selector, cases, .. } => {
                collect_expr_calls(selector, out);
                for case in cases {
                    for sel in &case.selectors {
                        collect_expr_calls(sel, out);
                    }
                    collect_fn_calls(&case.body, out);
                }
            }
            Stmt::Break(_) | Stmt::Continue(_) | Stmt::Discard(_) => {}
        }
    }
}

fn collect_expr_calls<'a>(expr: &'a Expr, out: &mut Vec<&'a str>) {
    match expr {
        Expr::Lit(_) | Expr::Ident(_) => {}
        Expr::Unary { expr, .. } | Expr::Member { base: expr, .. } => {
            collect_expr_calls(expr, out);
        }
        Expr::Binary { left, right, .. } => {
            collect_expr_calls(left, out);
            collect_expr_calls(right, out);
        }
        Expr::Index { base, index } => {
            collect_expr_calls(base, out);
            collect_expr_calls(index, out);
        }
        Expr::Call { callee, args, .. } => {
            out.push(callee.as_str());
            for a in args {
                collect_expr_calls(a, out);
            }
        }
    }
}

/// Returns non-entry helper functions ordered so every callee precedes every caller,
/// preserving deterministic declaration order for independent functions (and terminating on cycles).
pub(crate) fn topo_sorted_helpers(functions: &[FnDecl]) -> Vec<&FnDecl> {
    let by_name: HashMap<&str, &FnDecl> = functions
        .iter()
        .filter(|f| !is_entry_point_fn(f))
        .map(|f| (f.name.as_str(), f))
        .collect();
    let mut visited: HashSet<&str> = HashSet::with_capacity(by_name.len());
    let mut order: Vec<&FnDecl> = Vec::with_capacity(by_name.len());
    fn visit<'a>(
        f: &'a FnDecl,
        by_name: &HashMap<&'a str, &'a FnDecl>,
        visited: &mut HashSet<&'a str>,
        order: &mut Vec<&'a FnDecl>,
    ) {
        if !visited.insert(f.name.as_str()) {
            return;
        }
        let mut calls = Vec::new();
        collect_fn_calls(&f.body, &mut calls);
        for callee in calls {
            if let Some(&dep) = by_name.get(callee) {
                visit(dep, by_name, visited, order);
            }
        }
        order.push(f);
    }
    for f in functions {
        if !is_entry_point_fn(f) {
            visit(f, &by_name, &mut visited, &mut order);
        }
    }
    order
}