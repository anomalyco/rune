//! Abstract syntax tree for the SkSL/AGSL frontend.

#![forbid(unsafe_code)]

use super::SkslType;
use crate::lexer::Span;

#[derive(Debug)]
pub(super) struct Program {
    pub decls: Vec<Decl>,
}

#[derive(Debug)]
pub(super) enum Decl {
    Uniform {
        name: String,
        ty: SkslType,
        is_color: bool,
        span: Span,
    },
    ChildShader {
        name: String,
        span: Span,
    },
    GlobalVar {
        is_const: bool,
        ty: SkslType,
        name: String,
        init: Option<Expr>,
        span: Span,
    },
    Function(FnDecl),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ParamQual {
    In,
    Const,
    Out,
    InOut,
}

#[derive(Debug)]
pub(super) struct Param {
    pub name: String,
    pub ty: SkslType,
    pub qual: ParamQual,
    pub span: Span,
}

#[derive(Debug)]
pub(super) struct FnDecl {
    pub name: String,
    pub ret: SkslType,
    pub params: Vec<Param>,
    pub body: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug)]
pub(super) struct VarItem {
    pub name: String,
    pub init: Option<Expr>,
    pub span: Span,
}

#[derive(Debug)]
pub(super) enum ForInit {
    None,
    VarDecl { is_const: bool, ty: SkslType, items: Vec<VarItem> },
    Expr(Expr),
}

#[derive(Debug)]
pub(super) enum Stmt {
    Empty,
    Block(Vec<Stmt>),
    VarDecl { is_const: bool, ty: SkslType, items: Vec<VarItem> },
    Expr(Expr),
    If { cond: Expr, then_branch: Box<Stmt>, else_branch: Option<Box<Stmt>>, span: Span },
    For { init: ForInit, cond: Option<Expr>, update: Option<Expr>, body: Box<Stmt>, span: Span },
    While { cond: Expr, body: Box<Stmt>, span: Span },
    DoWhile { body: Box<Stmt>, cond: Expr, span: Span },
    Return { value: Option<Expr>, span: Span },
    Break(Span),
    Continue(Span),
    Discard(Span),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UnOp {
    Pos,
    Neg,
    Not,
    BitNot,
    PreInc,
    PreDec,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PostOp {
    Inc,
    Dec,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Xor,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AssignOp {
    Set,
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

impl AssignOp {
    pub(super) const fn bin_op(self) -> Option<BinOp> {
        match self {
            Self::Set => None,
            Self::Add => Some(BinOp::Add),
            Self::Sub => Some(BinOp::Sub),
            Self::Mul => Some(BinOp::Mul),
            Self::Div => Some(BinOp::Div),
            Self::Mod => Some(BinOp::Mod),
            Self::BitAnd => Some(BinOp::BitAnd),
            Self::BitOr => Some(BinOp::BitOr),
            Self::BitXor => Some(BinOp::BitXor),
            Self::Shl => Some(BinOp::Shl),
            Self::Shr => Some(BinOp::Shr),
        }
    }
}

#[derive(Debug)]
pub(super) struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug)]
pub(super) enum ExprKind {
    Bool(bool),
    Int(i64),
    Float(String),
    Ident(String),
    Unary { op: UnOp, expr: Box<Expr> },
    Postfix { op: PostOp, expr: Box<Expr> },
    Binary { op: BinOp, left: Box<Expr>, right: Box<Expr> },
    Assign { op: AssignOp, lhs: Box<Expr>, rhs: Box<Expr> },
    Ternary { cond: Box<Expr>, then_expr: Box<Expr>, else_expr: Box<Expr> },
    Call { callee: String, args: Vec<Expr> },
    MethodCall { recv: Box<Expr>, method: String, args: Vec<Expr> },
    Member { base: Box<Expr>, field: String },
    Index { base: Box<Expr>, index: Box<Expr> },
}
