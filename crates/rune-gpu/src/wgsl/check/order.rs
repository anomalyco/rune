//! Unified topological dependency ordering and cycle checking for WGSL module-scope declarations.
//!
//! WGSL makes module-scope `const`, `alias`, and `struct` declarations visible across the whole
//! module regardless of source order. This pass validates uniqueness across `const`/`alias`/`struct`
//! names, runs an iterative 3-color DFS over the unified declaration graph (starting in ascending
//! source-span order so independent declarations keep their original relative order), resolves
//! constants, aliases, and structs in post-order, and rewrites `Module::{consts, aliases, structs}`
//! so downstream backends emit every dependency before its dependents.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use super::matrix::{collect_expr_idents, collect_space_structs, collect_type_idents};
use super::{CheckCtx, Scalar, Type};
use crate::wgsl::WgslError;
use crate::wgsl::ast::{AddressSpace, AttrArg, Module, TypeExpr};
use crate::wgsl::lexer::Span;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeclKind {
    Const,
    Alias,
    Struct,
}

impl DeclKind {
    fn label(self) -> &'static str {
        match self {
            Self::Const => "const",
            Self::Alias => "alias",
            Self::Struct => "struct",
        }
    }

    fn tie_rank(self) -> u8 {
        match self {
            Self::Const => 0,
            Self::Struct => 1,
            Self::Alias => 2,
        }
    }
}

#[derive(Clone, Copy)]
enum DeclNode {
    Const(usize),
    Alias(usize),
    Struct(usize),
}

#[derive(Clone, Copy)]
struct DeclCounts {
    consts: usize,
    aliases: usize,
}

impl DeclNode {
    fn index(self) -> usize {
        match self {
            Self::Const(i) | Self::Alias(i) | Self::Struct(i) => i,
        }
    }

    fn slot(self, counts: DeclCounts) -> usize {
        match self {
            Self::Const(i) => i,
            Self::Alias(i) => counts.consts + i,
            Self::Struct(i) => counts.consts + counts.aliases + i,
        }
    }

    fn meta<'a>(self, ast: &'a Module) -> (DeclKind, &'a str, Span) {
        match self {
            Self::Const(i) => (DeclKind::Const, ast.consts[i].name.as_str(), ast.consts[i].span),
            Self::Alias(i) => (DeclKind::Alias, ast.aliases[i].name.as_str(), ast.aliases[i].span),
            Self::Struct(i) => (DeclKind::Struct, ast.structs[i].name.as_str(), ast.structs[i].span),
        }
    }
}

fn reorder_in_place<T>(items: &mut Vec<T>, order: &[usize]) {
    let mut slots: Vec<Option<T>> = items.drain(..).map(Some).collect();
    for &idx in order {
        if let Some(item) = slots[idx].take() {
            items.push(item);
        }
    }
}

fn collect_decl_refs<'a>(node: DeclNode, ast: &'a Module, out: &mut Vec<&'a str>) {
    out.clear();
    match node {
        DeclNode::Const(i) => {
            let c = &ast.consts[i];
            if let Some(ty) = &c.ty {
                collect_type_idents(ty, out);
            }
            collect_expr_idents(&c.init, out);
        }
        DeclNode::Alias(i) => collect_type_idents(&ast.aliases[i].ty, out),
        DeclNode::Struct(i) => {
            for f in &ast.structs[i].fields {
                for attr in &f.attrs {
                    for arg in &attr.args {
                        if let AttrArg::Expr(e) = arg {
                            collect_expr_idents(e, out);
                        }
                    }
                }
                collect_type_idents(&f.ty, out);
            }
        }
    }
}

pub(super) fn resolve_module_declarations(
    ast: &mut Module,
    ctx: &mut CheckCtx,
) -> Result<(), WgslError> {
    let counts = DeclCounts { consts: ast.consts.len(), aliases: ast.aliases.len() };
    let total = counts.consts + counts.aliases + ast.structs.len();

    let mut ordered_roots = Vec::with_capacity(total);
    ordered_roots.extend((0..ast.consts.len()).map(DeclNode::Const));
    ordered_roots.extend((0..ast.aliases.len()).map(DeclNode::Alias));
    ordered_roots.extend((0..ast.structs.len()).map(DeclNode::Struct));
    ordered_roots.sort_by_key(|&n| {
        let (kind, _, span) = n.meta(ast);
        (span.start, span.end, kind.tie_rank(), n.index())
    });

    let mut nodes: HashMap<&str, DeclNode> = HashMap::with_capacity(total);
    for &node in &ordered_roots {
        let (kind, name, span) = node.meta(ast);
        if let Some(prev) = nodes.insert(name, node) {
            let (prev_kind, _, _) = prev.meta(ast);
            let msg = if prev_kind == kind {
                format!("duplicate {} '{name}'", kind.label())
            } else {
                format!(
                    "duplicate {} declaration '{name}' (conflicts with {})",
                    kind.label(),
                    prev_kind.label()
                )
            };
            return Err(WgslError::at(span, msg));
        }
    }

    let mut state = vec![0u8; total];
    let mut post_order = Vec::with_capacity(total);
    let mut stack: Vec<(DeclNode, bool)> = Vec::new();
    let mut refs: Vec<&str> = Vec::new();

    for &root in &ordered_roots {
        if state[root.slot(counts)] != 0 {
            continue;
        }
        stack.push((root, false));
        while let Some((node, done)) = stack.pop() {
            let slot = node.slot(counts);
            if done {
                state[slot] = 2;
                post_order.push(node);
                continue;
            }
            if state[slot] != 0 {
                continue;
            }
            state[slot] = 1;
            stack.push((node, true));
            collect_decl_refs(node, ast, &mut refs);
            for &dep_name in refs.iter().rev() {
                if let Some(&dep) = nodes.get(dep_name) {
                    let dep_slot = dep.slot(counts);
                    if state[dep_slot] == 1 {
                        let (kind, name, span) = dep.meta(ast);
                        let what = if kind == DeclKind::Const { "constant" } else { "type" };
                        return Err(WgslError::at(
                            span,
                            format!("cyclic {what} declaration involving '{name}'"),
                        ));
                    }
                    if state[dep_slot] == 0 {
                        stack.push((dep, false));
                    }
                }
            }
        }
    }
    drop(refs);
    drop(nodes);

    let uniform_names = collect_space_structs(ast, AddressSpace::Uniform);
    let storage_names = collect_space_structs(ast, AddressSpace::Storage);
    let mut const_order = Vec::with_capacity(ast.consts.len());
    let mut alias_order = Vec::with_capacity(ast.aliases.len());
    let mut struct_order = Vec::with_capacity(ast.structs.len());

    for node in post_order {
        match node {
            DeclNode::Const(i) => {
                let c = &ast.consts[i];
                let resolved_hint = c.ty.as_ref().and_then(|t| match t {
                    TypeExpr::Named(n) if matches!(n.as_str(), "u32" | "i32" | "f32") => None,
                    _ => match ctx.resolve_type(t, c.span).ok()? {
                        Type::Scalar(Scalar::U32) => Some(TypeExpr::Named("u32".to_owned())),
                        Type::Scalar(Scalar::I32) => Some(TypeExpr::Named("i32".to_owned())),
                        Type::Scalar(Scalar::F32) => Some(TypeExpr::Named("f32".to_owned())),
                        _ => None,
                    },
                });
                let hint = resolved_hint.as_ref().or(c.ty.as_ref());
                if let Ok(val) = ctx.eval_const(&c.init, hint) {
                    ctx.consts.insert(c.name.clone(), val);
                }
                const_order.push(i);
            }
            DeclNode::Alias(i) => {
                let a = &ast.aliases[i];
                let ty = ctx.resolve_type(&a.ty, a.span)?;
                ctx.aliases.insert(a.name.clone(), ty);
                alias_order.push(i);
            }
            DeclNode::Struct(i) => {
                let s = &ast.structs[i];
                let in_u = uniform_names.contains(&s.name);
                let in_s = storage_names.contains(&s.name);
                let std_layout = if in_u {
                    let u_layout = ctx.layout_struct(s, true)?;
                    ctx.uniform_structs.insert(s.name.clone(), u_layout.clone());
                    if in_s { ctx.layout_struct(s, false)? } else { u_layout }
                } else {
                    ctx.layout_struct(s, false)?
                };
                ctx.structs.insert(s.name.clone(), std_layout);
                struct_order.push(i);
            }
        }
    }

    reorder_in_place(&mut ast.consts, &const_order);
    reorder_in_place(&mut ast.aliases, &alias_order);
    reorder_in_place(&mut ast.structs, &struct_order);
    Ok(())
}
