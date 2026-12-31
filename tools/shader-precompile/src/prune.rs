//! Constant-branch pruning for `PINNED_KIND`-specialized uber SPIR-V modules.
//!
//! `naga` does not fold `if` statements over module-scope `const` booleans or inline
//! `fragment_kind(i)` when `PINNED_KIND >= 0.0`, so each pinned uber variant would otherwise emit
//! every other primitive kind's fragment branches, helper functions, and resource bindings into
//! `uber_vulkan.spv` (and into every `vkCreateGraphicsPipelines` call).

use std::collections::HashMap;

use naga::compact::{KeepUnused, compact};
use naga::{
    Arena, BinaryOperator, Block, Constant, Expression, Function, Handle, Literal, Module,
    ScalarKind, Statement, Type, TypeInner, UnaryOperator,
};

#[derive(Clone, Copy, Debug, PartialEq)]
enum ConstVal {
    Bool(bool),
    F32(f32),
}

struct EvalCtx<'a> {
    types: &'a naga::UniqueArena<Type>,
    constants: &'a Arena<Constant>,
    global_exprs: &'a Arena<Expression>,
    const_fns: &'a HashMap<Handle<Function>, ConstVal>,
}

impl EvalCtx<'_> {
    fn eval_global(&self, handle: Handle<Expression>) -> Option<ConstVal> {
        self.eval_in(self.global_exprs, handle)
    }

    fn eval_in(&self, exprs: &Arena<Expression>, handle: Handle<Expression>) -> Option<ConstVal> {
        match exprs[handle] {
            Expression::Literal(Literal::Bool(b)) => Some(ConstVal::Bool(b)),
            Expression::Literal(Literal::F32(f)) => Some(ConstVal::F32(f)),
            Expression::Literal(Literal::AbstractFloat(f)) => Some(ConstVal::F32(f as f32)),
            Expression::ZeroValue(ty) => match self.types[ty].inner {
                TypeInner::Scalar(s) if s.kind == ScalarKind::Bool => Some(ConstVal::Bool(false)),
                TypeInner::Scalar(s) if s.kind == ScalarKind::Float && s.width == 4 => {
                    Some(ConstVal::F32(0.0))
                }
                _ => None,
            },
            Expression::Constant(c) => self.eval_global(self.constants[c].init),
            Expression::CallResult(f) => self.const_fns.get(&f).copied(),
            Expression::Unary { op, expr } => match (op, self.eval_in(exprs, expr)?) {
                (UnaryOperator::LogicalNot, ConstVal::Bool(b)) => Some(ConstVal::Bool(!b)),
                (UnaryOperator::Negate, ConstVal::F32(f)) => Some(ConstVal::F32(-f)),
                _ => None,
            },
            Expression::Binary { op, left, right } => match op {
                BinaryOperator::LogicalAnd => match self.eval_in(exprs, left) {
                    Some(ConstVal::Bool(false)) => Some(ConstVal::Bool(false)),
                    Some(ConstVal::Bool(true)) => self.eval_in(exprs, right),
                    _ => match self.eval_in(exprs, right) {
                        Some(ConstVal::Bool(false)) => Some(ConstVal::Bool(false)),
                        _ => None,
                    },
                },
                BinaryOperator::LogicalOr => match self.eval_in(exprs, left) {
                    Some(ConstVal::Bool(true)) => Some(ConstVal::Bool(true)),
                    Some(ConstVal::Bool(false)) => self.eval_in(exprs, right),
                    _ => match self.eval_in(exprs, right) {
                        Some(ConstVal::Bool(true)) => Some(ConstVal::Bool(true)),
                        _ => None,
                    },
                },
                _ => {
                    let l = self.eval_in(exprs, left)?;
                    let r = self.eval_in(exprs, right)?;
                    match (op, l, r) {
                        (BinaryOperator::Equal, ConstVal::F32(a), ConstVal::F32(b)) => {
                            Some(ConstVal::Bool(a == b))
                        }
                        (BinaryOperator::NotEqual, ConstVal::F32(a), ConstVal::F32(b)) => {
                            Some(ConstVal::Bool(a != b))
                        }
                        (BinaryOperator::Less, ConstVal::F32(a), ConstVal::F32(b)) => {
                            Some(ConstVal::Bool(a < b))
                        }
                        (BinaryOperator::LessEqual, ConstVal::F32(a), ConstVal::F32(b)) => {
                            Some(ConstVal::Bool(a <= b))
                        }
                        (BinaryOperator::Greater, ConstVal::F32(a), ConstVal::F32(b)) => {
                            Some(ConstVal::Bool(a > b))
                        }
                        (BinaryOperator::GreaterEqual, ConstVal::F32(a), ConstVal::F32(b)) => {
                            Some(ConstVal::Bool(a >= b))
                        }
                        (BinaryOperator::Equal, ConstVal::Bool(a), ConstVal::Bool(b)) => {
                            Some(ConstVal::Bool(a == b))
                        }
                        (BinaryOperator::NotEqual, ConstVal::Bool(a), ConstVal::Bool(b)) => {
                            Some(ConstVal::Bool(a != b))
                        }
                        _ => None,
                    }
                }
            },
            Expression::Select {
                condition,
                accept,
                reject,
            } => match self.eval_in(exprs, condition)? {
                ConstVal::Bool(true) => self.eval_in(exprs, accept),
                ConstVal::Bool(false) => self.eval_in(exprs, reject),
                _ => None,
            },
            _ => None,
        }
    }
}

fn is_terminator(stmt: &Statement) -> bool {
    matches!(
        stmt,
        Statement::Return { .. } | Statement::Kill | Statement::Break | Statement::Continue
    )
}

fn prune_block(ctx: &EvalCtx<'_>, exprs: &mut Arena<Expression>, block: Block) -> Block {
    let mut out = Block::new();
    for (stmt, span) in block.span_into_iter() {
        match stmt {
            Statement::Call {
                function,
                arguments,
                result,
            } => {
                if let (Some(&val), Some(res)) = (ctx.const_fns.get(&function), result) {
                    // `CallResult` is never inside a `Statement::Emit` range, matching `Literal`.
                    exprs[res] = match val {
                        ConstVal::Bool(b) => Expression::Literal(Literal::Bool(b)),
                        ConstVal::F32(f) => Expression::Literal(Literal::F32(f)),
                    };
                    continue;
                }
                out.push(
                    Statement::Call {
                        function,
                        arguments,
                        result,
                    },
                    span,
                );
            }
            Statement::If {
                condition,
                accept,
                reject,
            } => {
                let cond = ctx.eval_in(exprs, condition);
                match cond {
                    Some(ConstVal::Bool(true)) => {
                        let taken = prune_block(ctx, exprs, accept);
                        let mut terminated = false;
                        for (s, sp) in taken.span_into_iter() {
                            terminated = is_terminator(&s);
                            out.push(s, sp);
                            if terminated {
                                break;
                            }
                        }
                        if terminated {
                            break;
                        }
                    }
                    Some(ConstVal::Bool(false)) => {
                        let taken = prune_block(ctx, exprs, reject);
                        let mut terminated = false;
                        for (s, sp) in taken.span_into_iter() {
                            terminated = is_terminator(&s);
                            out.push(s, sp);
                            if terminated {
                                break;
                            }
                        }
                        if terminated {
                            break;
                        }
                    }
                    _ => {
                        let accept = prune_block(ctx, exprs, accept);
                        let reject = prune_block(ctx, exprs, reject);
                        out.push(
                            Statement::If {
                                condition,
                                accept,
                                reject,
                            },
                            span,
                        );
                    }
                }
            }
            Statement::Block(inner) => {
                let inner = prune_block(ctx, exprs, inner);
                let mut terminated = false;
                for (s, sp) in inner.span_into_iter() {
                    terminated = is_terminator(&s);
                    out.push(s, sp);
                    if terminated {
                        break;
                    }
                }
                if terminated {
                    break;
                }
            }
            Statement::Loop {
                body,
                continuing,
                break_if,
            } => {
                let body = prune_block(ctx, exprs, body);
                let continuing = prune_block(ctx, exprs, continuing);
                out.push(
                    Statement::Loop {
                        body,
                        continuing,
                        break_if,
                    },
                    span,
                );
            }
            Statement::Switch {
                selector,
                mut cases,
            } => {
                for case in &mut cases {
                    let body = std::mem::take(&mut case.body);
                    case.body = prune_block(ctx, exprs, body);
                }
                out.push(Statement::Switch { selector, cases }, span);
            }
            other => {
                let terminated = is_terminator(&other);
                out.push(other, span);
                if terminated {
                    break;
                }
            }
        }
    }
    out
}

/// Returns the constant return value of a side-effect-free function whose body unconditionally
/// returns a constant expression (such as `fragment_kind` once `PINNED_KIND >= 0.0` is folded).
fn pure_const_return(ctx: &EvalCtx<'_>, func: &Function) -> Option<ConstVal> {
    for stmt in func.body.iter() {
        match stmt {
            Statement::Emit(_) => continue,
            Statement::Return { value: Some(v) } => return ctx.eval_in(&func.expressions, *v),
            _ => return None,
        }
    }
    None
}

/// Returns `true` and folds constant branches + strips unreachable functions, globals, and types
/// when `module` declares `const PINNED_KIND: f32` with a non-negative value. Unpinned modules
/// (including `PINNED_KIND = -1.0` and all non-uber shaders) are left untouched.
pub(crate) fn prune_pinned_kind(module: &mut Module) -> bool {
    let empty_fns = HashMap::new();
    let probe = EvalCtx {
        types: &module.types,
        constants: &module.constants,
        global_exprs: &module.global_expressions,
        const_fns: &empty_fns,
    };
    let is_pinned = module.constants.iter().any(|(_, c)| {
        c.name.as_deref() == Some("PINNED_KIND")
            && matches!(probe.eval_global(c.init), Some(ConstVal::F32(k)) if k >= 0.0)
    });
    if !is_pinned {
        return false;
    }

    let mut const_fns: HashMap<Handle<Function>, ConstVal> = HashMap::new();
    let handles: Vec<Handle<Function>> = module.functions.iter().map(|(h, _)| h).collect();
    for handle in handles {
        let ctx = EvalCtx {
            types: &module.types,
            constants: &module.constants,
            global_exprs: &module.global_expressions,
            const_fns: &const_fns,
        };
        let func = &mut module.functions[handle];
        let body = std::mem::take(&mut func.body);
        func.body = prune_block(&ctx, &mut func.expressions, body);
        // Drop `let` debug names so `naga::compact` does not retain `CallResult` expressions
        // from pruned branches whose `Statement::Call` (and callee) were removed.
        func.named_expressions.clear();
        if let Some(val) = pure_const_return(&ctx, func) {
            const_fns.insert(handle, val);
        }
    }

    let ctx = EvalCtx {
        types: &module.types,
        constants: &module.constants,
        global_exprs: &module.global_expressions,
        const_fns: &const_fns,
    };
    for ep in &mut module.entry_points {
        let body = std::mem::take(&mut ep.function.body);
        ep.function.body = prune_block(&ctx, &mut ep.function.expressions, body);
        ep.function.named_expressions.clear();
    }

    compact(module, KeepUnused::No);
    true
}
