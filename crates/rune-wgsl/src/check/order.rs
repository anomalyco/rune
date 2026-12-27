//! Unified topological dependency ordering and cycle checking for WGSL module-scope declarations.
//!
//! WGSL makes module-scope `const`, `alias`, and `struct` declarations visible across the whole
//! module regardless of source order. This pass validates uniqueness across `const`/`alias`/`struct`
//! names, runs a min-heap Kahn topological sort keyed by ascending source-span position so
//! independent declarations preserve their exact original relative order, resolves constants,
//! aliases, and structs in dependency order, and rewrites `Module::{consts, aliases, structs}` so
//! downstream backends emit every dependency before its dependents.

#![forbid(unsafe_code)]

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use super::matrix::{collect_expr_idents, collect_space_structs, collect_type_idents};
use super::{CheckCtx, Scalar, Type};
use crate::WgslError;
use crate::ast::{AddressSpace, AttrArg, Module, TypeExpr};
use crate::lexer::Span;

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

impl DeclNode {
    fn index(self) -> usize {
        match self {
            Self::Const(i) | Self::Alias(i) | Self::Struct(i) => i,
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

struct Csr {
    offsets: Vec<usize>,
    edges: Vec<usize>,
}

impl Csr {
    fn row(&self, node: usize) -> &[usize] {
        &self.edges[self.offsets[node]..self.offsets[node + 1]]
    }

    fn transpose(&self, out_degree: &mut [usize]) -> Self {
        let total = out_degree.len();
        let mut offsets = Vec::with_capacity(total + 1);
        let mut cursor = 0;
        offsets.push(0);
        for &deg in out_degree.iter() {
            cursor += deg;
            offsets.push(cursor);
        }
        out_degree.copy_from_slice(&offsets[..total]);
        let mut edges = vec![0; cursor];
        for rank in 0..total {
            for &dep in self.row(rank) {
                edges[out_degree[dep]] = rank;
                out_degree[dep] += 1;
            }
        }
        Self { offsets, edges }
    }
}

fn find_cycle_error(
    ast: &Module,
    ordered_roots: &[DeclNode],
    deps: &Csr,
    in_degree: &[usize],
) -> WgslError {
    // Every vertex left with `in_degree > 0` after Kahn's sort has at least one remaining
    // dependency in `deps`, so walking forward along remaining dependencies stops on a cycle node.
    let mut cur = in_degree.iter().position(|&d| d > 0).unwrap_or(0);
    let mut visited = vec![false; ordered_roots.len()];
    while !visited[cur] {
        visited[cur] = true;
        if let Some(&next) = deps.row(cur).iter().find(|&&d| in_degree[d] > 0) {
            cur = next;
        } else {
            break;
        }
    }
    let (kind, name, span) = ordered_roots[cur].meta(ast);
    let what = if kind == DeclKind::Const { "constant" } else { "type" };
    WgslError::at(span, format!("cyclic {what} declaration involving '{name}'"))
}

fn sort_decl_nodes(slice: &mut [DeclNode], ast: &Module) {
    let lt = |a: DeclNode, b: DeclNode| {
        let (ka, _, sa) = a.meta(ast);
        let (kb, _, sb) = b.meta(ast);
        (sa.start, sa.end, ka.tie_rank(), a.index()) < (sb.start, sb.end, kb.tie_rank(), b.index())
    };
    if slice.len() <= 20 {
        for i in 1..slice.len() {
            let mut j = i;
            while j > 0 && lt(slice[j], slice[j - 1]) {
                slice.swap(j - 1, j);
                j -= 1;
            }
        }
        return;
    }
    let sift_down = |s: &mut [DeclNode], mut root: usize, end: usize| {
        loop {
            let left = root * 2 + 1;
            if left >= end {
                break;
            }
            let right = left + 1;
            let largest = if right < end && lt(s[left], s[right]) { right } else { left };
            if !lt(s[root], s[largest]) {
                break;
            }
            s.swap(root, largest);
            root = largest;
        }
    };
    for start in (0..slice.len() / 2).rev() {
        sift_down(slice, start, slice.len());
    }
    for end in (2..=slice.len()).rev() {
        slice.swap(0, end - 1);
        sift_down(slice, 0, end - 1);
    }
}

pub(super) fn resolve_module_declarations(
    ast: &mut Module,
    ctx: &mut CheckCtx,
) -> Result<(), WgslError> {
    let total = ast.consts.len() + ast.aliases.len() + ast.structs.len();

    let mut ordered_roots = Vec::with_capacity(total);
    ordered_roots.extend((0..ast.consts.len()).map(DeclNode::Const));
    ordered_roots.extend((0..ast.aliases.len()).map(DeclNode::Alias));
    ordered_roots.extend((0..ast.structs.len()).map(DeclNode::Struct));
    // `(kind.tie_rank(), index)` is unique across every declaration, so ordering is strictly total
    // and `sort_decl_nodes` matches `sort_by_key` without pulling in `rune_core` or `driftsort`.
    sort_decl_nodes(&mut ordered_roots, ast);

    let mut nodes: HashMap<&str, usize> = HashMap::with_capacity(total);
    for (rank, &node) in ordered_roots.iter().enumerate() {
        let (kind, name, span) = node.meta(ast);
        if let Some(prev_rank) = nodes.insert(name, rank) {
            let (prev_kind, _, _) = ordered_roots[prev_rank].meta(ast);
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

    let mut dep_offsets = Vec::with_capacity(total + 1);
    dep_offsets.push(0);
    let mut dep_edges = Vec::new();
    let mut in_degree = vec![0usize; total];
    let mut out_degree = vec![0usize; total];
    let mut seen_stamp = vec![usize::MAX; total];
    let mut refs: Vec<&str> = Vec::new();
    for (rank, &node) in ordered_roots.iter().enumerate() {
        collect_decl_refs(node, ast, &mut refs);
        for &dep_name in &refs {
            if let Some(&dep) = nodes.get(dep_name)
                && seen_stamp[dep] != rank
            {
                seen_stamp[dep] = rank;
                dep_edges.push(dep);
                out_degree[dep] += 1;
            }
        }
        let end = dep_edges.len();
        in_degree[rank] = end - dep_offsets[rank];
        dep_offsets.push(end);
    }
    drop(refs);
    drop(nodes);
    drop(seen_stamp);
    let deps = Csr { offsets: dep_offsets, edges: dep_edges };
    let dependents = deps.transpose(&mut out_degree);
    drop(out_degree);

    let mut ready: BinaryHeap<Reverse<usize>> = BinaryHeap::new();
    for (rank, &deg) in in_degree.iter().enumerate() {
        if deg == 0 {
            ready.push(Reverse(rank));
        }
    }

    let mut post_order = Vec::with_capacity(total);
    while let Some(Reverse(rank)) = ready.pop() {
        post_order.push(ordered_roots[rank]);
        for &next in dependents.row(rank) {
            in_degree[next] -= 1;
            if in_degree[next] == 0 {
                ready.push(Reverse(next));
            }
        }
    }
    if post_order.len() < total {
        return Err(find_cycle_error(ast, &ordered_roots, &deps, &in_degree));
    }

    let uniform_names = collect_space_structs(ast, AddressSpace::Uniform);
    let storage_names = collect_space_structs(ast, AddressSpace::Storage);
    let override_names: HashSet<&str> = ast.overrides.iter().map(|o| o.name.as_str()).collect();
    let mut const_order = Vec::with_capacity(ast.consts.len());
    let mut alias_order = Vec::with_capacity(ast.aliases.len());
    let mut struct_order = Vec::with_capacity(ast.structs.len());

    for node in post_order {
        match node {
            DeclNode::Const(i) => {
                let c = &ast.consts[i];
                let resolved_hint = c.ty.as_ref().and_then(|t| match t {
                    TypeExpr::Named(n) if matches!(n.as_str(), "u32" | "i32" | "f32" | "f16") => {
                        None
                    }
                    _ => match ctx.resolve_type(t, c.span).ok()? {
                        Type::Scalar(Scalar::U32) => Some(TypeExpr::Named("u32".to_owned())),
                        Type::Scalar(Scalar::I32) => Some(TypeExpr::Named("i32".to_owned())),
                        Type::Scalar(Scalar::F32) => Some(TypeExpr::Named("f32".to_owned())),
                        Type::Scalar(Scalar::F16) => Some(TypeExpr::Named("f16".to_owned())),
                        _ => None,
                    },
                });
                let hint = resolved_hint.as_ref().or(c.ty.as_ref());
                let env = super::eval::ConstEnv {
                    consts: &ctx.consts,
                    composite_consts: &ctx.composite_consts,
                    f16_names: super::eval::F16Lookup::Set(&ctx.f16_consts),
                    locals: &[],
                    overrides: Some(&override_names),
                    structs: &ctx.structs,
                    aliases: &ctx.aliases,
                    span: c.span,
                };
                let res = env.check(&c.init, hint, 0)?;
                if res.is_some_and(|(_, is_f16)| is_f16)
                    || matches!(hint, Some(TypeExpr::Named(n)) if n == "f16")
                {
                    ctx.f16_consts.insert(c.name.clone());
                }
                if let Some((val, _)) = res {
                    ctx.consts.insert(c.name.clone(), val);
                } else {
                    ctx.composite_consts.insert(c.name.clone());
                }
                const_order.push(i);
            }
            DeclNode::Alias(i) => {
                let a = &ast.aliases[i];
                let (ty, depth) = ctx.resolve_type_at_depth(&a.ty, a.span, false, 0)?;
                ctx.aliases.insert(a.name.clone(), ty);
                ctx.alias_depths.insert(a.name.clone(), depth);
                alias_order.push(i);
            }
            DeclNode::Struct(i) => {
                let s = &ast.structs[i];
                let in_u = uniform_names.contains(&s.name);
                let in_s = storage_names.contains(&s.name);
                let (std_layout, struct_depth) = if in_u {
                    let (u_layout, u_depth) = ctx.layout_struct(s, true)?;
                    ctx.uniform_structs.insert(s.name.clone(), u_layout.clone());
                    if in_s { ctx.layout_struct(s, false)? } else { (u_layout, u_depth) }
                } else {
                    ctx.layout_struct(s, false)?
                };
                ctx.structs.insert(s.name.clone(), std_layout);
                ctx.struct_depths.insert(s.name.clone(), struct_depth);
                struct_order.push(i);
            }
        }
    }

    reorder_in_place(&mut ast.consts, &const_order);
    reorder_in_place(&mut ast.aliases, &alias_order);
    reorder_in_place(&mut ast.structs, &struct_order);
    Ok(())
}
