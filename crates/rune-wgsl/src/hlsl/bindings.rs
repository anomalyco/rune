//! Entry-point lexical reachability analysis and collision-free HLSL SM 5.1 global register
//! emission matching `Dx12PipelineLayout`'s `RootSignatureBindings`.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use super::helpers::{entry_stage, format_hlsl_f32, hlsl_ident, hlsl_scalar, hlsl_type_from_resolved};
use super::io::{SpecialConstantsNames, needs_vertex_special_constants};
use super::matrix::{emit_cbuffer_global, topo_sorted_consts};
use super::ptr::{OccupiedRegisters, RegisterClass, global_register_class};
use super::texture::hlsl_storage_tex_elem;
use super::HlslWriter;
use crate::WgslError;
use crate::ast::{
    AccessMode, AddressSpace, Expr, FnDecl, Stmt, TemplateArg, TypeExpr, collect_fn_calls,
    is_entry_point_fn,
};
use crate::check::{GlobalBindingInfo, Type, ValidatedModule};

/// First free sampler register in `space0` past DX12's reserved `s0..s4095` sampler heap ranges.
const SAMPLER_HEAP_SPACE0_END: u32 = 4096;

/// Entry-point-scoped reachability sets, or unfiltered (`None`) when emitting the entire module.
pub(super) struct Reachability {
    functions: Option<HashSet<String>>,
    globals: Option<HashSet<String>>,
}

impl Reachability {
    pub(super) fn includes_fn(&self, name: &str) -> bool {
        self.functions.as_ref().is_none_or(|set| set.contains(name))
    }

    pub(super) fn includes_global(&self, name: &str) -> bool {
        self.globals.as_ref().is_none_or(|set| set.contains(name))
    }
}

/// Computes the user functions and globals statically reachable from `entry_point`.
///
/// Returns unfiltered reachability when `entry_point` is `None`. When `entry_point` does not match
/// any entry point in `module`, returns empty reachability sets without panicking.
pub(super) fn collect_reachability(
    module: &ValidatedModule,
    entry_point: Option<&str>,
) -> Reachability {
    let Some(ep_name) = entry_point else {
        return Reachability { functions: None, globals: None };
    };
    let fns: HashMap<&str, &FnDecl> =
        module.ast.functions.iter().map(|f| (f.name.as_str(), f)).collect();
    let globals: HashSet<&str> = module.globals().iter().map(|g| g.name.as_str()).collect();
    let mut visited_fns: HashSet<&str> = HashSet::new();
    let mut used_globals: HashSet<&str> = HashSet::new();
    let mut worklist: Vec<&FnDecl> = Vec::new();

    if let Some(&ep) = fns.get(ep_name)
        && entry_stage(&ep.attrs).is_some()
    {
        visited_fns.insert(ep.name.as_str());
        worklist.push(ep);
    }

    let mut walker = ReachabilityWalker {
        fns: &fns,
        globals: &globals,
        visited_fns: &mut visited_fns,
        used_globals: &mut used_globals,
        worklist: &mut worklist,
    };
    let mut locals: Vec<&str> = Vec::new();
    while let Some(decl) = walker.worklist.pop() {
        locals.clear();
        for p in &decl.params {
            walker.bind_local(p.name.as_str(), &mut locals);
        }
        walker.walk_block(&decl.body, &mut locals);
    }

    Reachability {
        functions: Some(visited_fns.into_iter().map(str::to_owned).collect()),
        globals: Some(used_globals.into_iter().map(str::to_owned).collect()),
    }
}

struct ReachabilityWalker<'a, 'b> {
    fns: &'b HashMap<&'a str, &'a FnDecl>,
    globals: &'b HashSet<&'a str>,
    visited_fns: &'b mut HashSet<&'a str>,
    used_globals: &'b mut HashSet<&'a str>,
    worklist: &'b mut Vec<&'a FnDecl>,
}

impl<'a> ReachabilityWalker<'a, '_> {
    fn bind_local(&self, name: &'a str, locals: &mut Vec<&'a str>) {
        // Only names matching a module global can affect `Expr::Ident` reachability; keeping
        // them deduplicated avoids heap growth for non-shadowing locals and nested shadows.
        if self.globals.contains(name) && !locals.contains(&name) {
            locals.push(name);
        }
    }

    fn walk_block(&mut self, stmts: &'a [Stmt], locals: &mut Vec<&'a str>) {
        let mark = locals.len();
        for stmt in stmts {
            self.walk_stmt(stmt, locals);
        }
        locals.truncate(mark);
    }

    fn walk_stmt(&mut self, stmt: &'a Stmt, locals: &mut Vec<&'a str>) {
        match stmt {
            Stmt::Block(stmts) => self.walk_block(stmts, locals),
            Stmt::Let { name, init, .. } | Stmt::Const { name, init, .. } => {
                self.walk_expr(init, locals);
                self.bind_local(name.as_str(), locals);
            }
            Stmt::Var { name, init, .. } => {
                if let Some(expr) = init {
                    self.walk_expr(expr, locals);
                }
                self.bind_local(name.as_str(), locals);
            }
            Stmt::Assign { lhs, rhs, .. } => {
                self.walk_expr(lhs, locals);
                self.walk_expr(rhs, locals);
            }
            Stmt::PhonyAssign { rhs, .. } | Stmt::Expr(rhs) => self.walk_expr(rhs, locals),
            Stmt::IncrDecr { lhs, .. } => self.walk_expr(lhs, locals),
            Stmt::Return { value, .. } => {
                if let Some(expr) = value {
                    self.walk_expr(expr, locals);
                }
            }
            Stmt::If { cond, then_body, else_body, .. } => {
                self.walk_expr(cond, locals);
                self.walk_block(then_body, locals);
                if let Some(eb) = else_body {
                    self.walk_block(eb, locals);
                }
            }
            Stmt::For { init, cond, update, body, .. } => {
                let mark = locals.len();
                if let Some(init_stmt) = init {
                    self.walk_stmt(init_stmt, locals);
                }
                if let Some(cond_expr) = cond {
                    self.walk_expr(cond_expr, locals);
                }
                if let Some(update_stmt) = update {
                    self.walk_stmt(update_stmt, locals);
                }
                self.walk_block(body, locals);
                locals.truncate(mark);
            }
            Stmt::While { cond, body, .. } => {
                self.walk_expr(cond, locals);
                self.walk_block(body, locals);
            }
            Stmt::Loop { body, continuing, .. } => {
                let mark = locals.len();
                for s in body {
                    self.walk_stmt(s, locals);
                }
                if let Some(cont) = continuing {
                    for s in cont {
                        self.walk_stmt(s, locals);
                    }
                }
                locals.truncate(mark);
            }
            Stmt::Switch { selector, cases, .. } => {
                self.walk_expr(selector, locals);
                for case in cases {
                    for sel in &case.selectors {
                        self.walk_expr(sel, locals);
                    }
                    self.walk_block(&case.body, locals);
                }
            }
            Stmt::Break(_) | Stmt::Continue(_) | Stmt::Discard(_) => {}
        }
    }

    fn walk_expr(&mut self, expr: &'a Expr, locals: &[&'a str]) {
        match expr {
            Expr::Lit(_) => {}
            Expr::Ident(name) => {
                let key = name.as_str();
                if self.globals.contains(key) && !locals.contains(&key) {
                    self.used_globals.insert(key);
                }
            }
            Expr::Unary { expr, .. } | Expr::Member { base: expr, .. } => {
                self.walk_expr(expr, locals);
            }
            Expr::Binary { left, right, .. } | Expr::Index { base: left, index: right } => {
                self.walk_expr(left, locals);
                self.walk_expr(right, locals);
            }
            Expr::Call { callee, template_args, args } => {
                for ta in template_args {
                    if let TemplateArg::Expr(expr) = ta {
                        self.walk_expr(expr, locals);
                    }
                }
                for arg in args {
                    self.walk_expr(arg, locals);
                }
                if let Some(&target) = self.fns.get(callee.as_str())
                    && self.visited_fns.insert(target.name.as_str())
                {
                    self.worklist.push(target);
                }
            }
        }
    }
}

/// Pre-collects every user-declared local identifier inside `stmts` (plus its escaped HLSL form)
/// so alpha-renamed shadowing locals never collide with a declaration later in the same function.
pub(super) fn collect_stmt_local_names(stmts: &[Stmt], out: &mut HashSet<String>) {
    for stmt in stmts {
        collect_one_stmt_local_names(stmt, out);
    }
}

fn collect_one_stmt_local_names(stmt: &Stmt, out: &mut HashSet<String>) {
    match stmt {
        Stmt::Block(stmts) => collect_stmt_local_names(stmts, out),
        Stmt::Let { name, .. } | Stmt::Const { name, .. } | Stmt::Var { name, .. } => {
            out.insert(name.clone());
            out.insert(hlsl_ident(name));
        }
        Stmt::If { then_body, else_body, .. } => {
            collect_stmt_local_names(then_body, out);
            if let Some(eb) = else_body {
                collect_stmt_local_names(eb, out);
            }
        }
        Stmt::For { init, update, body, .. } => {
            if let Some(init_stmt) = init {
                collect_one_stmt_local_names(init_stmt, out);
            }
            if let Some(update_stmt) = update {
                collect_one_stmt_local_names(update_stmt, out);
            }
            collect_stmt_local_names(body, out);
        }
        Stmt::While { body, .. } => collect_stmt_local_names(body, out),
        Stmt::Loop { body, continuing, .. } => {
            collect_stmt_local_names(body, out);
            if let Some(cont) = continuing {
                collect_stmt_local_names(cont, out);
            }
        }
        Stmt::Switch { cases, .. } => {
            for case in cases {
                collect_stmt_local_names(&case.body, out);
            }
        }
        Stmt::Assign { .. }
        | Stmt::PhonyAssign { .. }
        | Stmt::IncrDecr { .. }
        | Stmt::Return { .. }
        | Stmt::Break(_)
        | Stmt::Continue(_)
        | Stmt::Discard(_)
        | Stmt::Expr(_) => {}
    }
}

fn claim_reg(
    explicit: Option<(u32, u32)>,
    emitted: &mut HashSet<(u32, u32)>,
    cursor: &mut Option<(u32, u32)>,
    occupied: &mut HashSet<(u32, u32)>,
    class: char,
) -> Result<(u32, u32), WgslError> {
    if let Some(sr) = explicit
        && emitted.insert(sr)
    {
        occupied.insert(sr);
        return Ok(sr);
    }
    let sr = alloc_reg(cursor, occupied, class)?;
    emitted.insert(sr);
    Ok(sr)
}

fn next_slot(slot: (u32, u32)) -> Option<(u32, u32)> {
    if let Some(next_reg) = slot.1.checked_add(1) {
        Some((slot.0, next_reg))
    } else {
        slot.0.checked_add(1).map(|next_space| (next_space, 0))
    }
}

pub(super) fn alloc_reg(
    cursor: &mut Option<(u32, u32)>,
    occupied: &mut HashSet<(u32, u32)>,
    class: char,
) -> Result<(u32, u32), WgslError> {
    while let Some(slot) = *cursor {
        *cursor = next_slot(slot);
        if occupied.insert(slot) {
            return Ok(slot);
        }
    }
    Err(WgslError::msg(format!("exhausted HLSL '{class}' register space")))
}

/// Returns reachable non-entry helper functions ordered callee-before-caller using an explicit
/// post-order workstack (no recursion; preserves declaration order for independent helpers).
pub(super) fn topo_sorted_reachable_helpers<'a>(
    functions: &'a [FnDecl],
    reachable: &Reachability,
) -> Vec<&'a FnDecl> {
    let by_name: HashMap<&'a str, &'a FnDecl> = functions
        .iter()
        .filter(|f| !is_entry_point_fn(f) && reachable.includes_fn(&f.name))
        .map(|f| (f.name.as_str(), f))
        .collect();
    let mut visited: HashSet<&'a str> = HashSet::with_capacity(by_name.len());
    let mut order: Vec<&'a FnDecl> = Vec::with_capacity(by_name.len());
    let mut stack: Vec<(&'a FnDecl, bool)> = Vec::new();
    let mut calls: Vec<&'a str> = Vec::new();
    for f in functions {
        if !by_name.contains_key(f.name.as_str()) || visited.contains(f.name.as_str()) {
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

impl<'a> HlslWriter<'a> {
    pub(super) fn write_consts_and_overrides(&mut self) -> Result<(), WgslError> {
        for c in topo_sorted_consts(&self.module.ast.consts) {
            let ident = hlsl_ident(&c.name);
            if let Some((elem_ty, len, rhs)) =
                self.try_format_array_init(c.ty.as_ref(), Some(&c.init))
            {
                writeln!(self.out, "static const {elem_ty} {ident}[{len}] = {rhs};").ok();
                continue;
            }
            if self.is_array_decl(c.ty.as_ref(), Some(&c.init)) {
                return Err(WgslError::msg(format!(
                    "HLSL: cannot determine constant length for array '{}'",
                    c.name
                )));
            }
            let ty_str = c.ty.as_ref().map(|t| self.hlsl_type_expr(t)).unwrap_or_else(|| {
                let ty = self.infer_hlsl_expr_type(&c.init);
                self.const_types_cache.borrow_mut().insert(c.name.clone(), ty.clone());
                ty
            });
            let expr = self.emit_expr(&c.init);
            writeln!(self.out, "static const {ty_str} {ident} = {expr};").ok();
        }
        for o in &self.module.ast.overrides {
            let ty_str = o
                .ty
                .as_ref()
                .map(|t| self.hlsl_type_expr(t))
                .or_else(|| {
                    self.module.overrides.get(&o.name).map(|(t, _)| hlsl_type_from_resolved(t))
                })
                .unwrap_or_else(|| "float".to_owned());
            let val = if let Some(&v) = self.opts.overrides.get(&o.name) {
                match ty_str.as_str() {
                    "bool" => if !v.is_nan() && v != 0.0 { "true".to_owned() } else { "false".to_owned() },
                    "uint" => format!("{}u", if v.is_nan() { 0 } else { v as u32 }),
                    "int" => format!("{}", if v.is_nan() { 0 } else { v as i32 }),
                    _ => format_hlsl_f32(v),
                }
            } else if let Some(init) = &o.init {
                self.emit_expr(init)
            } else {
                "0".to_owned()
            };
            writeln!(self.out, "static const {ty_str} {} = {val};", hlsl_ident(&o.name)).ok();
        }
        if !self.module.ast.consts.is_empty() || !self.module.ast.overrides.is_empty() {
            self.out.push('\n');
        }
        Ok(())
    }

    fn format_hlsl_global_type_and_dims(&self, ty: &Type) -> (String, String) {
        let mut cur = ty;
        let mut dims = String::new();
        while let Type::Array { elem, len: Some(n), .. } = cur {
            write!(dims, "[{n}]").ok();
            cur = elem;
        }
        (hlsl_type_from_resolved(cur), dims)
    }

    fn format_array_init_expr(&self, ty: &Type, expr: &Expr) -> String {
        let Type::Array { elem, len: Some(_), .. } = ty else {
            return self.emit_expr(expr);
        };
        match expr {
            Expr::Call { callee, args, .. } if callee == "array" && !args.is_empty() => {
                let elems: Vec<String> =
                    args.iter().map(|a| self.format_array_init_expr(elem, a)).collect();
                format!("{{ {} }}", elems.join(", "))
            }
            Expr::Call { callee, .. } if callee == "array" => {
                let (base_ty, dims) = self.format_hlsl_global_type_and_dims(ty);
                format!("({base_ty}{dims})0")
            }
            other => self.emit_expr(other),
        }
    }

    fn check_cbv_conflict(
        &self,
        globals: &[GlobalBindingInfo],
        target: (u32, u32),
        option_name: &str,
    ) -> Result<(), WgslError> {
        if let Some(conflict) = globals.iter().find(|g| {
            self.reachable.includes_global(&g.name)
                && matches!(global_register_class(g), Some(RegisterClass::Cbv))
                && self
                    .opts
                    .resource_map
                    .get(&(g.group.unwrap_or(0), g.binding.unwrap_or(0)))
                    == Some(&target)
        }) {
            return Err(WgslError::msg(format!(
                "HLSL {option_name} (b{}, space{}) collides with uniform '{}' at @group({}) @binding({})",
                target.1,
                target.0,
                conflict.name,
                conflict.group.unwrap_or(0),
                conflict.binding.unwrap_or(0)
            )));
        }
        Ok(())
    }

    pub(super) fn write_globals(&mut self) -> Result<(), WgslError> {
        let globals: &'a [GlobalBindingInfo] = self.module.globals();
        let mut cbv = Some((0u32, 0u32));
        let mut srv = Some((0u32, 0u32));
        let mut uav = Some((0u32, 0u32));
        let mut smp_cursors: HashMap<u32, Option<(u32, u32)>> = HashMap::new();

        let has_imm = globals
            .iter()
            .any(|g| g.space == AddressSpace::Immediate && self.reachable.includes_global(&g.name));
        let needs_special = self.opts.special_constants_register.is_some()
            && needs_vertex_special_constants(self.module, self.opts.entry_point.as_deref());
        let mut occupied = OccupiedRegisters::from_options(globals, self.opts, &self.reachable);
        if let Some(sc) = self.opts.special_constants_register {
            occupied.cbv.insert(sc);
        }
        let mut emitted_cbv: HashSet<(u32, u32)> = HashSet::new();
        let mut emitted_srv: HashSet<(u32, u32)> = HashSet::new();
        let mut emitted_uav: HashSet<(u32, u32)> = HashSet::new();
        let mut emitted_smp: HashSet<(u32, u32)> = HashSet::new();
        let mut emitted_any = false;

        if has_imm {
            let (sp, reg) = if let Some(imm) = self.opts.immediates_register {
                self.check_cbv_conflict(globals, imm, "immediates_register")?;
                occupied.cbv.insert(imm);
                imm
            } else {
                let mut imm_cursor = Some((0u32, 0u32));
                alloc_reg(&mut imm_cursor, &mut occupied.cbv, 'b')?
            };
            emitted_cbv.insert((sp, reg));
            for g in globals {
                if g.space == AddressSpace::Immediate && self.reachable.includes_global(&g.name) {
                    emit_cbuffer_global(&mut self.out, self.module, "_Imm", &g.name, &g.ty, reg, sp)?;
                    emitted_any = true;
                }
            }
            cbv = Some((1, 1));
        } else if let Some(imm) = self.opts.immediates_register {
            occupied.cbv.insert(imm);
        }

        if needs_special && let Some(sc @ (sp, reg)) = self.opts.special_constants_register {
            if emitted_cbv.contains(&sc) {
                return Err(WgslError::msg(format!(
                    "HLSL special_constants_register (b{reg}, space{sp}) collides with immediates_register"
                )));
            }
            self.check_cbv_conflict(globals, sc, "special_constants_register")?;
            emitted_cbv.insert(sc);
            let names = SpecialConstantsNames::allocate(self.module);
            writeln!(
                self.out,
                "cbuffer {} : register(b{reg}, space{sp}) {{ uint {}; uint {}; uint {}; }};",
                names.cbuffer, names.first_vertex, names.first_instance, names.other
            )
            .ok();
            self.special_constants = Some(names);
            emitted_any = true;
        }

        let use_heap = !self.opts.sampler_index_buffers.is_empty();
        let mut sampler_ordinals: HashMap<(u32, u32), u32> = HashMap::new();
        if use_heap {
            // Key reachable heap-indexed sampler ordinals by `(group, binding)`: honor explicit
            // `resource_map` ordinals (`Dx12PipelineLayout` order), and pack unmapped slots from 0.
            let mut has_heap_cmp = false;
            let (mut used, mut counts, mut unmapped) = (HashSet::new(), HashMap::new(), Vec::new());
            for g in globals {
                let key = (g.group.unwrap_or(0), g.binding.unwrap_or(0));
                if !self.reachable.includes_global(&g.name)
                    || !matches!(g.ty, Type::Sampler | Type::SamplerComparison)
                    || !self.opts.sampler_index_buffers.contains_key(&key.0)
                {
                    continue;
                }
                has_heap_cmp |= g.ty == Type::SamplerComparison;
                if let Some(&(_, ord)) = self.opts.resource_map.get(&key) {
                    sampler_ordinals.insert(key, ord);
                    used.insert((key.0, ord));
                } else {
                    unmapped.push(key);
                }
            }
            for key in unmapped {
                sampler_ordinals.entry(key).or_insert_with(|| {
                    let ord = counts.entry(key.0).or_insert(0);
                    while !used.insert((key.0, *ord)) {
                        *ord += 1;
                    }
                    let cur = *ord;
                    *ord = cur.saturating_add(1);
                    cur
                });
            }
            self.out.push_str("SamplerState _SamplerHeap[2048] : register(s0, space0);\n");
            if has_heap_cmp {
                // Aliases the same 2048-slot DX12 sampler heap at `s2048..s4095, space0`
                // (`Dx12PipelineLayout` binds both ranges at descriptor offset 0).
                self.out.push_str(
                    "SamplerComparisonState _SamplerCmpHeap[2048] : register(s2048, space0);\n",
                );
            }
            for (&group, &sr) in &self.opts.sampler_index_buffers {
                let (sp, reg) =
                    claim_reg(Some(sr), &mut emitted_srv, &mut srv, &mut occupied.srv, 't')?;
                writeln!(
                    self.out,
                    "StructuredBuffer<uint> _SamplerIdx_{group} : register(t{reg}, space{sp});"
                )
                .ok();
            }
            emitted_any = true;
        }

        for g in globals {
            if !self.reachable.includes_global(&g.name) || g.space == AddressSpace::Immediate {
                continue;
            }
            if g.space == AddressSpace::Private {
                let (base_ty, dims) = self.format_hlsl_global_type_and_dims(&g.ty);
                if let Type::Array { elem, .. } = &g.ty {
                    self.global_array_elems.insert(g.name.clone(), hlsl_type_from_resolved(elem));
                }
                let init_expr = self
                    .module
                    .ast
                    .globals
                    .iter()
                    .find(|d| d.name == g.name)
                    .and_then(|d| d.init.as_ref());
                let init = match init_expr {
                    Some(e) if !dims.is_empty() => self.format_array_init_expr(&g.ty, e),
                    Some(e) => self.emit_expr(e),
                    None => format!("({base_ty}{dims})0"),
                };
                writeln!(self.out, "static {base_ty} {}{dims} = {init};", hlsl_ident(&g.name)).ok();
                emitted_any = true;
                continue;
            }
            if g.space == AddressSpace::Workgroup {
                let (base_ty, dims) = self.format_hlsl_global_type_and_dims(&g.ty);
                if let Type::Array { elem, .. } = &g.ty {
                    self.global_array_elems.insert(g.name.clone(), hlsl_type_from_resolved(elem));
                }
                writeln!(self.out, "groupshared {base_ty} {}{dims};", hlsl_ident(&g.name)).ok();
                emitted_any = true;
                continue;
            }
            let key = (g.group.unwrap_or(0), g.binding.unwrap_or(0));
            let explicit = self.opts.resource_map.get(&key).copied();
            match &g.ty {
                Type::Sampler | Type::SamplerComparison => {
                    if self.opts.sampler_index_buffers.contains_key(&key.0) {
                        let ord = sampler_ordinals.get(&key).copied().unwrap_or(0);
                        let heap = if g.ty == Type::SamplerComparison {
                            "_SamplerCmpHeap"
                        } else {
                            "_SamplerHeap"
                        };
                        writeln!(self.out, "#define {} {heap}[_SamplerIdx_{}[{ord}]]", hlsl_ident(&g.name), key.0)
                            .ok();
                    } else {
                        if let Some((sp, reg)) = explicit
                            && use_heap
                            && sp == 0
                            && reg < SAMPLER_HEAP_SPACE0_END
                        {
                            return Err(WgslError::msg(format!(
                                "HLSL explicit sampler register (s{reg}, space0) for '{}' at @group({}) @binding({}) collides with _SamplerHeap range s0..s{}",
                                g.name,
                                key.0,
                                key.1,
                                SAMPLER_HEAP_SPACE0_END - 1
                            )));
                        }
                        let (sp, reg) = if let Some(sr) = explicit
                            && emitted_smp.insert(sr)
                        {
                            occupied.smp.insert(sr);
                            sr
                        } else {
                            let cursor = smp_cursors.entry(key.0).or_insert(Some((key.0, 0)));
                            if let Some((sp, reg)) = cursor
                                && use_heap
                                && *sp == 0
                                && *reg < SAMPLER_HEAP_SPACE0_END
                            {
                                *reg = SAMPLER_HEAP_SPACE0_END;
                            }
                            let sr = alloc_reg(cursor, &mut occupied.smp, 's')?;
                            emitted_smp.insert(sr);
                            sr
                        };
                        let st = if g.ty == Type::SamplerComparison {
                            "SamplerComparisonState"
                        } else {
                            "SamplerState"
                        };
                        writeln!(self.out, "{st} {} : register(s{reg}, space{sp});", hlsl_ident(&g.name)).ok();
                    }
                    emitted_any = true;
                }
                Type::Texture2d(s)
                | Type::Texture3d(s)
                | Type::Texture2dArray(s)
                | Type::TextureCube(s) => {
                    let (sp, reg) =
                        claim_reg(explicit, &mut emitted_srv, &mut srv, &mut occupied.srv, 't')?;
                    let kind = match &g.ty {
                        Type::Texture2d(_) => {
                            let is_ms = matches!(
                                self.global_ast_type(&g.name),
                                Some(TypeExpr::Template { name, .. }) if name == "texture_multisampled_2d"
                            );
                            if is_ms { "Texture2DMS" } else { "Texture2D" }
                        }
                        Type::Texture3d(_) => "Texture3D",
                        Type::Texture2dArray(_) => "Texture2DArray",
                        Type::TextureCube(_) => {
                            let is_arr = matches!(
                                self.global_ast_type(&g.name),
                                Some(TypeExpr::Template { name, .. }) if name == "texture_cube_array"
                            );
                            if is_arr { "TextureCubeArray" } else { "TextureCube" }
                        }
                        _ => unreachable!(),
                    };
                    writeln!(
                        self.out,
                        "{kind}<{}4> {} : register(t{reg}, space{sp});",
                        hlsl_scalar(*s),
                        hlsl_ident(&g.name)
                    )
                    .ok();
                    emitted_any = true;
                }
                Type::TextureDepth2d => {
                    let (sp, reg) =
                        claim_reg(explicit, &mut emitted_srv, &mut srv, &mut occupied.srv, 't')?;
                    let ty = self
                        .global_ast_type(&g.name)
                        .map(|te| self.hlsl_type_expr(te))
                        .unwrap_or_else(|| "Texture2D<float>".to_owned());
                    writeln!(self.out, "{ty} {} : register(t{reg}, space{sp});", hlsl_ident(&g.name)).ok();
                    emitted_any = true;
                }
                Type::TextureStorage2d { format, .. } => {
                    let (sp, reg) =
                        claim_reg(explicit, &mut emitted_uav, &mut uav, &mut occupied.uav, 'u')?;
                    let elem = hlsl_storage_tex_elem(format);
                    writeln!(
                        self.out,
                        "RWTexture2D<{elem}> {} : register(u{reg}, space{sp});",
                        hlsl_ident(&g.name)
                    )
                    .ok();
                    emitted_any = true;
                }
                _ if g.space == AddressSpace::Uniform => {
                    let (sp, reg) =
                        claim_reg(explicit, &mut emitted_cbv, &mut cbv, &mut occupied.cbv, 'b')?;
                    emit_cbuffer_global(&mut self.out, self.module, "_U", &g.name, &g.ty, reg, sp)?;
                    emitted_any = true;
                }
                _ if g.space == AddressSpace::Storage => {
                    // Matches DX12 raw buffer views (`D3D12_BUFFER_{SRV,UAV}_FLAG_RAW`).
                    // Unannotated `var<storage>` defaults to read-only in WGSL.
                    if g.access != Some(AccessMode::ReadWrite) {
                        let (sp, reg) = claim_reg(
                            explicit,
                            &mut emitted_srv,
                            &mut srv,
                            &mut occupied.srv,
                            't',
                        )?;
                        writeln!(
                            self.out,
                            "ByteAddressBuffer {} : register(t{reg}, space{sp});",
                            hlsl_ident(&g.name)
                        )
                        .ok();
                    } else {
                        let (sp, reg) = claim_reg(
                            explicit,
                            &mut emitted_uav,
                            &mut uav,
                            &mut occupied.uav,
                            'u',
                        )?;
                        writeln!(
                            self.out,
                            "RWByteAddressBuffer {} : register(u{reg}, space{sp});",
                            hlsl_ident(&g.name)
                        )
                        .ok();
                    }
                    emitted_any = true;
                }
                _ => {}
            }
        }
        if emitted_any {
            self.out.push('\n');
        }
        Ok(())
    }
}
