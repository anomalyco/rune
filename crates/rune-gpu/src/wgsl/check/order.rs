//! Topological dependency ordering and cycle checking for WGSL module-scope declarations.
//!
//! WGSL makes module-scope `const`, `alias`, and `struct` declarations visible across the whole
//! module regardless of source order. This pass checks for duplicate type names and declaration
//! cycles, evaluates scalar constants in dependency order, resolves interleaved aliases and
//! structs in post-order, and rewrites `Module::{consts, aliases, structs}` in that order so
//! downstream backends emit dependencies before dependents while keeping original declaration order
//! for independent items.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use super::CheckCtx;
use super::matrix::{collect_expr_idents, collect_space_structs, detect_const_cycles};
use crate::wgsl::WgslError;
use crate::wgsl::ast::{
    AddressSpace, AliasDecl, ConstDecl, Module, StructDecl, TemplateArg, TypeExpr,
};

#[derive(Clone, Copy)]
enum TypeDeclNode {
    Alias(usize),
    Struct(usize),
}

impl TypeDeclNode {
    fn slot(self, alias_count: usize) -> usize {
        match self {
            Self::Alias(i) => i,
            Self::Struct(i) => alias_count + i,
        }
    }
}

pub(super) fn resolve_module_declarations(
    ast: &mut Module,
    ctx: &mut CheckCtx,
) -> Result<(), WgslError> {
    resolve_consts(&mut ast.consts, ctx)?;
    resolve_types(ast, ctx)
}

fn reorder_in_place<T>(items: &mut Vec<T>, order: &[usize]) {
    let mut slots: Vec<Option<T>> = items.drain(..).map(Some).collect();
    for &idx in order {
        if let Some(item) = slots[idx].take() {
            items.push(item);
        }
    }
}

fn collect_type_refs<'a>(te: &'a TypeExpr, out: &mut Vec<&'a str>) {
    match te {
        TypeExpr::Named(name) => out.push(name.as_str()),
        TypeExpr::Template { args, .. } => {
            for arg in args {
                if let TemplateArg::Type(inner) = arg {
                    collect_type_refs(inner, out);
                }
            }
        }
    }
}

fn resolve_consts(consts: &mut Vec<ConstDecl>, ctx: &mut CheckCtx) -> Result<(), WgslError> {
    detect_const_cycles(consts)?;

    let by_name: HashMap<&str, usize> =
        consts.iter().enumerate().map(|(i, c)| (c.name.as_str(), i)).collect();
    let mut state = vec![0u8; consts.len()];
    let mut post_order = Vec::with_capacity(consts.len());

    fn visit(
        idx: usize,
        consts: &[ConstDecl],
        by_name: &HashMap<&str, usize>,
        state: &mut [u8],
        post_order: &mut Vec<usize>,
    ) {
        if state[idx] != 0 {
            return;
        }
        state[idx] = 1;
        let mut refs = Vec::new();
        collect_expr_idents(&consts[idx].init, &mut refs);
        for name in refs {
            if let Some(&dep) = by_name.get(name) {
                visit(dep, consts, by_name, state, post_order);
            }
        }
        state[idx] = 2;
        post_order.push(idx);
    }

    for i in 0..consts.len() {
        visit(i, consts, &by_name, &mut state, &mut post_order);
    }
    drop(by_name);

    reorder_in_place(consts, &post_order);

    for c in consts.iter() {
        if let Ok(val) = ctx.eval_const(&c.init, c.ty.as_ref()) {
            ctx.consts.insert(c.name.clone(), val);
        }
    }
    Ok(())
}

fn resolve_types(ast: &mut Module, ctx: &mut CheckCtx) -> Result<(), WgslError> {
    let alias_count = ast.aliases.len();
    let struct_count = ast.structs.len();
    let mut nodes: HashMap<&str, TypeDeclNode> = HashMap::with_capacity(alias_count + struct_count);
    for (i, a) in ast.aliases.iter().enumerate() {
        if nodes.insert(a.name.as_str(), TypeDeclNode::Alias(i)).is_some() {
            return Err(WgslError::at(a.span, format!("duplicate alias '{}'", a.name)));
        }
    }
    for (i, s) in ast.structs.iter().enumerate() {
        if let Some(prev) = nodes.insert(s.name.as_str(), TypeDeclNode::Struct(i)) {
            let msg = match prev {
                TypeDeclNode::Struct(_) => format!("duplicate struct '{}'", s.name),
                TypeDeclNode::Alias(_) => {
                    format!("duplicate type declaration '{}' (conflicts with alias)", s.name)
                }
            };
            return Err(WgslError::at(s.span, msg));
        }
    }

    let mut state = vec![0u8; alias_count + struct_count];
    let mut post_order = Vec::with_capacity(alias_count + struct_count);

    fn visit(
        node: TypeDeclNode,
        aliases: &[AliasDecl],
        structs: &[StructDecl],
        nodes: &HashMap<&str, TypeDeclNode>,
        state: &mut [u8],
        post_order: &mut Vec<TypeDeclNode>,
    ) -> Result<(), WgslError> {
        let slot = node.slot(aliases.len());
        if state[slot] == 2 {
            return Ok(());
        }
        let (name, span) = match node {
            TypeDeclNode::Alias(i) => (aliases[i].name.as_str(), aliases[i].span),
            TypeDeclNode::Struct(i) => (structs[i].name.as_str(), structs[i].span),
        };
        if state[slot] == 1 {
            return Err(WgslError::at(
                span,
                format!("cyclic type declaration involving '{name}'"),
            ));
        }
        state[slot] = 1;
        let mut refs = Vec::new();
        match node {
            TypeDeclNode::Alias(i) => collect_type_refs(&aliases[i].ty, &mut refs),
            TypeDeclNode::Struct(i) => {
                for f in &structs[i].fields {
                    collect_type_refs(&f.ty, &mut refs);
                }
            }
        }
        for dep_name in refs {
            if let Some(&dep) = nodes.get(dep_name) {
                visit(dep, aliases, structs, nodes, state, post_order)?;
            }
        }
        state[slot] = 2;
        post_order.push(node);
        Ok(())
    }

    // Walk structs before aliases so already-ordered `ast.structs` preserve exact source order
    // (keeping MSL/HLSL output snapshots stable) even when an alias refers to a later struct.
    for i in 0..struct_count {
        visit(
            TypeDeclNode::Struct(i),
            &ast.aliases,
            &ast.structs,
            &nodes,
            &mut state,
            &mut post_order,
        )?;
    }
    for i in 0..alias_count {
        visit(
            TypeDeclNode::Alias(i),
            &ast.aliases,
            &ast.structs,
            &nodes,
            &mut state,
            &mut post_order,
        )?;
    }
    drop(nodes);

    let uniform_names = collect_space_structs(ast, AddressSpace::Uniform);
    let storage_names = collect_space_structs(ast, AddressSpace::Storage);
    let mut alias_order = Vec::with_capacity(alias_count);
    let mut struct_order = Vec::with_capacity(struct_count);
    for node in post_order {
        match node {
            TypeDeclNode::Alias(i) => {
                let a = &ast.aliases[i];
                let ty = ctx.resolve_type(&a.ty, a.span)?;
                ctx.aliases.insert(a.name.clone(), ty);
                alias_order.push(i);
            }
            TypeDeclNode::Struct(i) => {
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
    reorder_in_place(&mut ast.aliases, &alias_order);
    reorder_in_place(&mut ast.structs, &struct_order);
    Ok(())
}
