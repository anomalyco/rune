//! Single-pass direct-use and fixed-point helper global reachability for MSL parameter pruning.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fmt::{self, Write as _};

use super::{GlobalSlot, MslWriter};
use super::bindings::{FnScope, ReachabilityWalker, ResolvedGlobals};
use super::ext_sizes::{RtaAlias, scalar_of_type};
use super::helpers::{LoopFrame, entry_stage, msl_ident, msl_scalar, msl_uniform_array_wrap};
use super::stage_in::RetWrap;
use crate::WgslError;
use crate::ast::{AddressSpace, Expr, FnDecl, Stmt, StructDecl, TemplateArg, TypeExpr};
use crate::check::{GlobalBindingInfo, Scalar, Type, ValidatedModule};

/// Computes a per-helper [`FnScope`] containing only globals transitively referenced by each
/// helper (or its callees), using one direct AST walk per helper plus fixed-point propagation so
/// cyclic helper ASTs still terminate.
pub(super) fn collect_helper_scopes(
    module: &ValidatedModule,
    resolved: &ResolvedGlobals,
    helper_names: &HashSet<String>,
) -> HashMap<String, FnScope> {
    if helper_names.is_empty()
        || (resolved.globals.is_empty()
            && resolved.workgroup_globals.is_empty()
            && resolved.private_globals.is_empty()
            && resolved.sizes_buffer.is_none())
    {
        return HashMap::new();
    }
    let helpers: Vec<_> = module
        .ast
        .functions
        .iter()
        .filter(|f| entry_stage(&f.attrs).is_none() && helper_names.contains(&f.name))
        .collect();
    if helpers.is_empty() {
        return HashMap::new();
    }
    let mod_globals = module.globals();
    let known_globals: HashSet<&str> = mod_globals.iter().map(|g| g.name.as_str()).collect();
    let global_idx: HashMap<&str, usize> =
        mod_globals.iter().enumerate().map(|(i, g)| (g.name.as_str(), i)).collect();
    let words_per_fn = mod_globals.len().div_ceil(64);
    let propagate = words_per_fn > 0 && helpers.len() > 1;
    let idx_by_name: HashMap<&str, usize> = if propagate {
        helpers.iter().enumerate().map(|(i, f)| (f.name.as_str(), i)).collect()
    } else {
        HashMap::new()
    };
    let mut walker = ReachabilityWalker {
        fns: HashMap::new(),
        known_globals,
        visited_fns: HashSet::new(),
        reachable_globals: HashSet::new(),
        direct_callees: Vec::new(),
        follow_calls: false,
    };
    let mut used_bits = vec![0u64; helpers.len() * words_per_fn];
    let mut edge_offsets: Vec<usize> =
        Vec::with_capacity(if propagate { helpers.len() + 1 } else { 0 });
    let mut edge_targets: Vec<usize> = Vec::new();
    if propagate {
        edge_offsets.push(0);
    }
    for (i, &f) in helpers.iter().enumerate() {
        walker.visited_fns.clear();
        walker.reachable_globals.clear();
        walker.direct_callees.clear();
        walker.visit_fn(f);
        let row_start = i * words_per_fn;
        for &g in &walker.reachable_globals {
            if let Some(&gid) = global_idx.get(g) {
                used_bits[row_start + gid / 64] |= 1u64 << (gid % 64);
            }
        }
        if propagate {
            let edge_start = edge_targets.len();
            for &callee in &walker.direct_callees {
                if let Some(&j) = idx_by_name.get(callee)
                    && j != i
                {
                    edge_targets.push(j);
                }
            }
            if edge_targets.len() - edge_start > 1 {
                edge_targets[edge_start..].sort_unstable();
                let mut write = edge_start + 1;
                for read in edge_start + 1..edge_targets.len() {
                    let target = edge_targets[read];
                    if target != edge_targets[write - 1] {
                        edge_targets[write] = target;
                        write += 1;
                    }
                }
                edge_targets.truncate(write);
            }
            edge_offsets.push(edge_targets.len());
        }
    }
    if propagate && !edge_targets.is_empty() {
        loop {
            let mut changed = false;
            for i in 0..helpers.len() {
                for &j in &edge_targets[edge_offsets[i]..edge_offsets[i + 1]] {
                    // Self-edges are filtered out when populating the CSR, so `i != j`.
                    let (dst, src) = if i < j {
                        let (a, b) = used_bits.split_at_mut(j * words_per_fn);
                        (&mut a[i * words_per_fn..(i + 1) * words_per_fn], &b[..words_per_fn])
                    } else {
                        let (a, b) = used_bits.split_at_mut(i * words_per_fn);
                        (&mut b[..words_per_fn], &a[j * words_per_fn..(j + 1) * words_per_fn])
                    };
                    for (d, &s) in dst.iter_mut().zip(src) {
                        let merged = *d | s;
                        if merged != *d {
                            *d = merged;
                            changed = true;
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }
    let has_global = |row: &[u64], name: &str| {
        global_idx.get(name).is_some_and(|&gid| row[gid / 64] & (1u64 << (gid % 64)) != 0)
    };
    helpers
        .into_iter()
        .enumerate()
        .map(|(i, f)| {
            let name = f.name.as_str();
            let row = &used_bits[i * words_per_fn..(i + 1) * words_per_fn];
            let globals = resolved
                .globals
                .iter()
                .filter(|g| has_global(row, g.name.as_str()))
                .cloned()
                .collect();
            let workgroup_globals = resolved
                .workgroup_globals
                .iter()
                .filter(|(n, _)| has_global(row, n.as_str()))
                .cloned()
                .collect();
            let private_globals = resolved
                .private_globals
                .iter()
                .filter(|pg| has_global(row, pg.name.as_str()))
                .cloned()
                .collect();
            let sizes_buffer =
                resolved.sizes_buffer.filter(|_| resolved.array_len_fns.contains(name));
            (name.to_owned(), FnScope { globals, workgroup_globals, private_globals, sizes_buffer })
        })
        .collect()
}

fn has_unsized_array(ty: &Type) -> bool {
    match ty {
        Type::Ptr { .. } => false,
        Type::Array { len: None, .. } => true,
        Type::Array { elem, .. } => has_unsized_array(elem),
        _ => false,
    }
}

fn collect_continuing_hoists<'a>(body: &'a [Stmt], cont: &'a [Stmt]) -> HashSet<&'a str> {
    let mut decls = HashSet::new();
    for s in body {
        if let Stmt::Let { name, .. } | Stmt::Const { name, .. } | Stmt::Var { name, .. } = s {
            decls.insert(name.as_str());
        }
    }
    if decls.is_empty() {
        return decls;
    }
    let mut walker = ReachabilityWalker {
        fns: HashMap::new(),
        known_globals: decls,
        visited_fns: HashSet::new(),
        reachable_globals: HashSet::new(),
        direct_callees: Vec::new(),
        follow_calls: false,
    };
    let mut locals = Vec::new();
    walker.visit_block(cont, &mut locals);
    walker.reachable_globals
}

const SPACES: &str = "                                                                ";

#[derive(Clone, Copy)]
pub(super) struct Indent(pub(super) usize);

impl fmt::Display for Indent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut rem = self.0.saturating_mul(4);
        while rem > 0 {
            let n = rem.min(SPACES.len());
            f.write_str(&SPACES[..n])?;
            rem -= n;
        }
        Ok(())
    }
}

enum ScopeUndo {
    Local(String, Option<Option<Type>>),
    LocalTy(String, Option<Type>),
    Rename(String, Option<String>),
    EmittedLocal(String, Option<String>),
    RtaAlias(String, Option<RtaAlias>),
}

#[derive(Default)]
pub(super) struct ScopeLog {
    undo: Vec<ScopeUndo>,
    depth: usize,
}

impl ScopeLog {
    pub(super) fn clear(&mut self) {
        self.undo.clear();
        self.depth = 0;
    }

    fn set<V>(
        &mut self,
        map: &mut HashMap<String, V>,
        key: &str,
        val: Option<V>,
        wrap: fn(String, Option<V>) -> ScopeUndo,
    ) {
        if let Some(v) = val {
            let prev = map.insert(key.to_owned(), v);
            if self.depth > 0 {
                self.undo.push(wrap(key.to_owned(), prev));
            }
        } else if let Some((k, prev)) = map.remove_entry(key) && self.depth > 0 {
            self.undo.push(wrap(k, Some(prev)));
        }
    }
}

fn restore_entry<V>(map: &mut HashMap<String, V>, key: String, prev: Option<V>) {
    if let Some(v) = prev {
        map.insert(key, v);
    } else {
        map.remove(&key);
    }
}

/// Precomputed SipHash `O(1)` lookup indices over module-scope WGSL declarations (first-wins).
pub(super) struct DeclIndexes<'a> {
    pub(super) global_by_name: HashMap<&'a str, &'a GlobalBindingInfo>,
    pub(super) struct_by_name: HashMap<&'a str, &'a StructDecl>,
    pub(super) fn_by_name: HashMap<&'a str, &'a FnDecl>,
    pub(super) override_names: HashSet<&'a str>,
    pub(super) storage_array_globals: HashSet<&'a str>,
}

impl<'a> DeclIndexes<'a> {
    pub(super) fn new(module: &'a ValidatedModule, globals: &[GlobalSlot]) -> Self {
        let mut global_by_name = HashMap::with_capacity(module.globals().len());
        for g in module.globals() {
            global_by_name.entry(g.name.as_str()).or_insert(g);
        }
        let mut struct_by_name = HashMap::with_capacity(module.ast.structs.len());
        for s in &module.ast.structs {
            struct_by_name.entry(s.name.as_str()).or_insert(s);
        }
        let mut fn_by_name = HashMap::with_capacity(module.ast.functions.len());
        for f in &module.ast.functions {
            fn_by_name.entry(f.name.as_str()).or_insert(f);
        }
        let override_names = module.ast.overrides.iter().map(|o| o.name.as_str()).collect();
        let mut storage_array_globals = HashSet::new();
        for g in globals {
            if g.space == AddressSpace::Storage
                && matches!(g.ty, Type::Array { .. })
                && let Some((&key, _)) = global_by_name.get_key_value(g.name.as_str())
            {
                storage_array_globals.insert(key);
            }
        }
        Self { global_by_name, struct_by_name, fn_by_name, override_names, storage_array_globals }
    }
}

fn promote_f16_const(ty: Type, is_f16: bool) -> Type {
    if !is_f16 {
        return ty;
    }
    match ty {
        Type::Scalar(Scalar::F32) => Type::Scalar(Scalar::F16),
        Type::Vec(n, Scalar::F32) => Type::Vec(n, Scalar::F16),
        other => other,
    }
}

enum DepWork<'a> {
    Expr(&'a Expr),
    Arg(&'a TemplateArg),
}

impl<'a> MslWriter<'a> {
    /// Populates `self.const_tys` for every distinct module `const` (first-wins) in module scope
    /// using an iterative Tarjan SCC traversal with an exhaustive expression/template-arg walk so
    /// forward references and deep chains resolve in linear `O(V + E)` time without recursing
    /// across constants, and every cycle member (including self-loops and overlapping cycles) is
    /// recorded as `None`.
    pub(super) fn precompute_const_tys(&mut self) {
        const RESOLVED: usize = usize::MAX;
        let consts = self.module.ast.consts.as_slice();
        if consts.is_empty() {
            return;
        }
        self.const_tys.reserve(consts.len());
        let mut const_idx: HashMap<&'a str, usize> = HashMap::with_capacity(consts.len());
        // `disc`: 0 = unvisited, `1..` = DFS discovery order, `RESOLVED` = typed or duplicate.
        let mut disc = vec![0usize; consts.len()];
        let mut has_pending = false;
        for (i, c) in consts.iter().enumerate() {
            let name = c.name.as_str();
            if *const_idx.entry(name).or_insert(i) != i {
                disc[i] = RESOLVED;
                continue;
            }
            if let Some(ty) = c.ty.as_ref().and_then(|t| self.resolve_type_expr(t)) {
                let ty = promote_f16_const(ty, self.f16_consts.contains(name));
                self.const_tys.insert(name, Some(ty));
                disc[i] = RESOLVED;
            } else {
                has_pending = true;
            }
        }
        if !has_pending {
            return;
        }
        let mut low = vec![0usize; consts.len()];
        let mut on_stack = vec![false; consts.len()];
        let mut self_loop = vec![false; consts.len()];
        let mut tarjan: Vec<usize> = Vec::new();
        let mut active: Vec<usize> = Vec::new();
        let mut stack: Vec<(usize, bool)> = Vec::new();
        let mut work: Vec<DepWork<'a>> = Vec::new();
        let mut next_disc = 1usize;
        for start in 0..consts.len() {
            if disc[start] != 0 {
                continue;
            }
            stack.push((start, false));
            while let Some((idx, expanded)) = stack.pop() {
                if expanded {
                    active.pop();
                    let idx_low = low[idx];
                    if let Some(&parent) = active.last() {
                        low[parent] = low[parent].min(idx_low);
                    }
                    if idx_low == disc[idx]
                        && let Some(start_pos) = tarjan.iter().rposition(|&m| m == idx)
                    {
                        let in_cycle = tarjan.len() - start_pos > 1;
                        for member in tarjan.drain(start_pos..) {
                            on_stack[member] = false;
                            let c = &consts[member];
                            let name = c.name.as_str();
                            let ty = if in_cycle || self_loop[member] {
                                None
                            } else {
                                let is_f16 = self.f16_consts.contains(name);
                                self.resolve_expr_type(&c.init)
                                    .map(|t| promote_f16_const(t, is_f16))
                            };
                            self.const_tys.insert(name, ty);
                        }
                    }
                    continue;
                }
                if disc[idx] != 0 {
                    if on_stack[idx]
                        && let Some(&parent) = active.last()
                    {
                        low[parent] = low[parent].min(disc[idx]);
                    }
                    continue;
                }
                disc[idx] = next_disc;
                low[idx] = next_disc;
                next_disc += 1;
                on_stack[idx] = true;
                tarjan.push(idx);
                active.push(idx);
                stack.push((idx, true));
                let dep_base = stack.len();
                work.push(DepWork::Expr(&consts[idx].init));
                while let Some(item) = work.pop() {
                    match item {
                        DepWork::Expr(expr) => match expr {
                            Expr::Ident(n) => {
                                let s = n.as_str();
                                if !self.global_by_name.contains_key(s)
                                    && !self.module.overrides.contains_key(s)
                                    && let Some(&dep) = const_idx.get(s)
                                {
                                    if dep == idx {
                                        self_loop[idx] = true;
                                    } else if disc[dep] == 0 {
                                        stack.push((dep, false));
                                    } else if on_stack[dep] {
                                        low[idx] = low[idx].min(disc[dep]);
                                    }
                                }
                            }
                            Expr::Unary { expr: inner, .. }
                            | Expr::Member { base: inner, .. } => work.push(DepWork::Expr(inner)),
                            Expr::Binary { left, right, .. } => {
                                work.push(DepWork::Expr(right));
                                work.push(DepWork::Expr(left));
                            }
                            Expr::Index { base, index } => {
                                work.push(DepWork::Expr(index));
                                work.push(DepWork::Expr(base));
                            }
                            Expr::Call { template_args, args, .. } => {
                                work.extend(args.iter().rev().map(DepWork::Expr));
                                work.extend(template_args.iter().rev().map(DepWork::Arg));
                            }
                            Expr::Lit(_) => {}
                        },
                        DepWork::Arg(arg) => match arg {
                            TemplateArg::Expr(e) => work.push(DepWork::Expr(e)),
                            TemplateArg::Type(TypeExpr::Template { args, .. }) => {
                                work.extend(args.iter().rev().map(DepWork::Arg));
                            }
                            TemplateArg::Type(TypeExpr::Named(_)) => {}
                        },
                    }
                }
                stack[dep_base..].reverse();
            }
        }
    }

    pub(super) fn enter_local_scope(&mut self) -> usize {
        self.scope.depth += 1;
        self.scope.undo.len()
    }

    pub(super) fn leave_local_scope(&mut self, mark: usize) {
        self.scope.depth -= 1;
        while self.scope.undo.len() > mark {
            let Some(entry) = self.scope.undo.pop() else { break };
            match entry {
                ScopeUndo::Local(k, v) => restore_entry(&mut self.locals, k, v),
                ScopeUndo::LocalTy(k, v) => restore_entry(&mut self.local_tys, k, v),
                ScopeUndo::Rename(k, v) => restore_entry(&mut self.renames, k, v),
                ScopeUndo::EmittedLocal(k, v) => restore_entry(&mut self.emitted_locals, k, v),
                ScopeUndo::RtaAlias(k, v) => restore_entry(&mut self.rta_aliases, k, v),
            }
        }
    }

    pub(super) fn insert_local(&mut self, name: &str, init_uniform: Option<Type>) {
        self.scope.set(&mut self.locals, name, Some(init_uniform), ScopeUndo::Local);
    }

    pub(super) fn set_local_ty(&mut self, name: &str, ty: Option<Type>) {
        self.scope.set(&mut self.local_tys, name, ty, ScopeUndo::LocalTy);
    }

    pub(super) fn insert_rename(&mut self, name: &str, renamed: String) {
        self.scope.set(&mut self.renames, name, Some(renamed), ScopeUndo::Rename);
    }

    pub(super) fn insert_emitted_local(&mut self, emitted: &str, wgsl_name: String) {
        self.scope.set(&mut self.emitted_locals, emitted, Some(wgsl_name), ScopeUndo::EmittedLocal);
    }

    pub(super) fn set_rta_alias(&mut self, name: &str, alias: Option<RtaAlias>) {
        self.scope.set(&mut self.rta_aliases, name, alias, ScopeUndo::RtaAlias);
    }

    /// Emits a WGSL `loop` with a `continuing` block, hoisting any top-level `body` declarations
    /// referenced free in `continuing` above `do { ... } while (false);` so they stay in scope.
    pub(super) fn write_loop_with_continuing(
        &mut self,
        body: &[Stmt],
        cont: &[Stmt],
        indent: usize,
        wrap_ret: Option<&RetWrap>,
    ) {
        let pre_pad = Indent(indent + 1);
        let body_pad = Indent(indent + 2);
        let hoist = collect_continuing_hoists(body, cont);
        if hoist.is_empty() {
            writeln!(self.out, "{pre_pad}bool _rune_cont = false;").ok();
            writeln!(self.out, "{pre_pad}do {{").ok();
            self.continuing_stack.push(LoopFrame::Continuing);
            self.write_scoped_stmts(body, indent + 2, wrap_ret);
            self.continuing_stack.pop();
            writeln!(self.out, "{body_pad}_rune_cont = true;").ok();
            writeln!(self.out, "{pre_pad}}} while (false);").ok();
            writeln!(self.out, "{pre_pad}if (!_rune_cont) {{ break; }}").ok();
            self.continuing_stack.push(LoopFrame::Plain);
            self.write_scoped_stmts(cont, indent + 1, wrap_ret);
            self.continuing_stack.pop();
            return;
        }
        let mark = self.enter_local_scope();
        let saved_out = std::mem::take(&mut self.out);
        let mut pre_decls = Vec::new();
        self.continuing_stack.push(LoopFrame::Continuing);
        for s in body {
            if !self.try_write_hoisted_loop_decl(s, &hoist, pre_pad, body_pad, &mut pre_decls) {
                self.write_stmt(s, indent + 2, wrap_ret);
            }
        }
        self.continuing_stack.pop();
        let body_out = std::mem::replace(&mut self.out, saved_out);
        writeln!(self.out, "{pre_pad}bool _rune_cont = false;").ok();
        for d in &pre_decls {
            writeln!(self.out, "{d}").ok();
        }
        writeln!(self.out, "{pre_pad}do {{").ok();
        self.out.push_str(&body_out);
        writeln!(self.out, "{body_pad}_rune_cont = true;").ok();
        writeln!(self.out, "{pre_pad}}} while (false);").ok();
        writeln!(self.out, "{pre_pad}if (!_rune_cont) {{ break; }}").ok();
        self.continuing_stack.push(LoopFrame::Plain);
        if !pre_decls.is_empty() {
            writeln!(self.out, "{pre_pad}{{").ok();
            self.write_scoped_stmts(cont, indent + 2, wrap_ret);
            writeln!(self.out, "{pre_pad}}}").ok();
        } else {
            self.write_scoped_stmts(cont, indent + 1, wrap_ret);
        }
        self.continuing_stack.pop();
        self.leave_local_scope(mark);
    }

    fn try_write_hoisted_loop_decl(
        &mut self,
        stmt: &Stmt,
        hoist: &HashSet<&str>,
        pre_pad: Indent,
        body_pad: Indent,
        pre_decls: &mut Vec<String>,
    ) -> bool {
        let (name, ty, init, is_let) = match stmt {
            Stmt::Let { name, ty, init, .. } => (name.as_str(), ty.as_ref(), Some(init), true),
            Stmt::Const { name, ty, init, .. } => (name.as_str(), ty.as_ref(), Some(init), false),
            Stmt::Var { name, ty, init, .. } => (name.as_str(), ty.as_ref(), init.as_ref(), false),
            _ => return false,
        };
        if !hoist.contains(name) {
            return false;
        }
        let rta = if is_let { init.and_then(|e| self.resolve_rta_ptr(e)) } else { None };
        let init_u = init.and_then(|e| self.resolve_msl_uniform_type(e));
        let declared = ty.and_then(|t| self.resolve_type_expr(t));
        let exp = declared.as_ref().and_then(scalar_of_type);
        let resolved_ty = declared.or_else(|| init.and_then(|e| self.resolve_msl_expr_type(e, exp)));
        let Some(ty_str) =
            self.resolve_hoisted_loop_type(ty, init, init_u.as_ref(), resolved_ty.as_ref())
        else {
            return false;
        };
        let rhs = init.map(|e| self.emit_expr_with_expected(e, exp));
        let base = msl_ident(name);
        let shadows_outer = self.locals.contains_key(name)
            || self.const_tys.contains_key(name)
            || self.override_names.contains(name);
        let temp_param = shadows_outer && self.param_names.insert(base.clone());
        let bound_u = if rhs.is_some() { init_u } else { None };
        let msl_name = self.bind_local(name, bound_u);
        if temp_param {
            self.param_names.remove(&base);
        }
        self.record_local_ty(name, resolved_ty);
        self.record_rta_alias(name, rta);
        pre_decls.push(format!("{pre_pad}{ty_str} {msl_name} = {{}};"));
        if let Some(rhs) = rhs {
            writeln!(self.out, "{body_pad}{msl_name} = {rhs};").ok();
        }
        true
    }

    pub(super) fn resolve_array_ctor_len(
        &self,
        template_args: &[TemplateArg],
        arg_len: usize,
    ) -> Option<u32> {
        let from_tpl = match template_args.get(1) {
            Some(TemplateArg::Expr(e)) => self.module.eval_const_u32(e),
            _ => None,
        };
        from_tpl.or_else(|| u32::try_from(arg_len).ok().filter(|&n| n > 0))
    }

    fn resolve_hoisted_loop_type(
        &self,
        ty: Option<&TypeExpr>,
        init: Option<&Expr>,
        init_u: Option<&Type>,
        resolved_ty: Option<&Type>,
    ) -> Option<String> {
        let base = self.msl_local_type_for_init(ty, init_u);
        if base != "auto" {
            return Some(base);
        }
        if !matches!(resolved_ty, Some(Type::Ptr { .. })) {
            match init_u {
                Some(Type::Struct(sn)) if self.shared_uniform_structs.contains(sn) => {
                    return Some(format!("_rune_u_{sn}"));
                }
                Some(Type::Array { elem, len: Some(n), .. }) => {
                    if let Some((tag, _, _)) = msl_uniform_array_wrap(elem) {
                        return Some(format!("metal::array<{tag}, {n}>"));
                    }
                    if let Type::Struct(sn) = &**elem
                        && self.shared_uniform_structs.contains(sn)
                    {
                        return Some(format!("metal::array<_rune_u_{sn}, {n}>"));
                    }
                }
                _ => {}
            }
        }
        if let Some(t) = resolved_ty
            && !has_unsized_array(t)
        {
            return Some(self.msl_type_resolved(t));
        }
        if let Some(Expr::Call { callee, template_args, .. }) = init
            && callee == "array"
            && let [TemplateArg::Type(elem_te), TemplateArg::Expr(len_expr)] =
                template_args.as_slice()
        {
            return Some(format!(
                "metal::array<{}, {}>",
                self.msl_type_expr(elem_te),
                self.emit_expr(len_expr)
            ));
        }
        None
    }
}

/// Maximum AST/type nodes expanded while emitting compute `var<workgroup>` zero-initialization,
/// preventing exponential output blowup on shared struct DAGs (arrays emit a loop, costing 1 node).
const MAX_WORKGROUP_ZERO_INIT_NODES: usize = 8_192;
const MAX_WORKGROUP_ZERO_INIT_DEPTH: usize = 64;

impl MslWriter<'_> {
    pub(super) fn write_workgroup_prologue(&mut self, workgroups: &[(String, Type)], li: Option<&str>) {
        if self.emit_error.borrow().is_some() {
            return;
        }
        let mut targets = Vec::with_capacity(workgroups.len());
        for (name, ty) in workgroups {
            let ptr = self.wg_ptr_names[name.as_str()].clone();
            let base = self.module_ident(name);
            let msl_ty = self.msl_type_resolved(ty);
            let target = if self.param_names.contains(&base) {
                if !self.locals.contains_key(name) {
                    let alias = self.alloc_numbered(&format!("_rune_wg_{name}"));
                    self.param_names.insert(alias.clone());
                    self.renames.insert(name.clone(), alias.clone());
                    writeln!(self.out, "    threadgroup {msl_ty}& {alias} = *{ptr};").ok();
                    alias
                } else {
                    format!("(*{ptr})")
                }
            } else {
                self.param_names.insert(base.clone());
                writeln!(self.out, "    threadgroup {msl_ty}& {base} = *{ptr};").ok();
                base
            };
            self.wg_arg_names.insert(name.clone(), target.clone());
            targets.push(target);
        }
        if let Some(li_name) = li {
            let mut budget = MAX_WORKGROUP_ZERO_INIT_NODES;
            writeln!(self.out, "    if ({li_name} == 0u) {{").ok();
            for (target, (_, ty)) in targets.iter().zip(workgroups) {
                if !self.write_zero_init_target(target, ty, 2, 0, &mut budget) {
                    break;
                }
            }
            writeln!(self.out, "    }}\n    threadgroup_barrier(mem_flags::mem_threadgroup);").ok();
        }
    }

    fn write_zero_init_target(
        &mut self,
        target: &str,
        ty: &Type,
        indent: usize,
        depth: usize,
        budget: &mut usize,
    ) -> bool {
        if *budget == 0 || depth > MAX_WORKGROUP_ZERO_INIT_DEPTH {
            let mut slot = self.emit_error.borrow_mut();
            if slot.is_none() {
                *slot = Some(WgslError::msg(
                    "MSL: workgroup zero-initialization exceeded maximum expansion budget",
                ));
            }
            return false;
        }
        *budget -= 1;
        let pad = Indent(indent);
        match ty {
            Type::Atomic(s) => {
                let z = if *s == Scalar::I32 { "0" } else { "0u" };
                writeln!(self.out, "{pad}atomic_store_explicit(&({target}), {z}, memory_order_relaxed);").ok();
            }
            Type::Scalar(s) => {
                let z = match s {
                    Scalar::Bool => "false",
                    Scalar::I32 => "0",
                    Scalar::U32 => "0u",
                    Scalar::F16 => "0.0h",
                    Scalar::F32 => "0.0f",
                };
                writeln!(self.out, "{pad}{target} = {z};").ok();
            }
            Type::Vec(n, Scalar::Bool) => {
                writeln!(self.out, "{pad}{target} = bool{n}(false);").ok();
            }
            Type::Vec(n, s) => {
                writeln!(self.out, "{pad}{target} = {}{n}(0);", msl_scalar(*s)).ok();
            }
            Type::Mat(c, r, s) => {
                let z = if *s == Scalar::F16 { "0.0h" } else { "0.0f" };
                writeln!(self.out, "{pad}{target} = {}{c}x{r}({z});", msl_scalar(*s)).ok();
            }
            Type::Array { elem, len: Some(n), .. } => {
                let idx = self.alloc_numbered("_rune_zi");
                writeln!(self.out, "{pad}for (uint {idx} = 0u; {idx} < {n}u; {idx}++) {{").ok();
                if !self.write_zero_init_target(&format!("{target}[{idx}]"), elem, indent + 1, depth + 1, budget) {
                    return false;
                }
                writeln!(self.out, "{pad}}}").ok();
            }
            Type::Struct(sn) => {
                let Some(fields) = self.module.struct_layout(sn).map(|sl| {
                    sl.fields.iter().map(|f| (f.name.clone(), f.ty.clone())).collect::<Vec<_>>()
                }) else {
                    return true;
                };
                for (fname, fty) in &fields {
                    if !self.write_zero_init_target(&format!("{target}.{}", msl_ident(fname)), fty, indent, depth + 1, budget) {
                        return false;
                    }
                }
            }
            _ => {}
        }
        true
    }
}
