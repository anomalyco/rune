//! Entry-point global reachability analysis and collision-free Metal binding slot allocation.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::helper_scope::collect_helper_scopes;
use super::helpers::{entry_stage, msl_ident};
use super::{GlobalSlot, MslBindTarget, MslOptions};
use crate::WgslError;
use crate::ast::*;
use crate::check::{Type, ValidatedModule};

/// Per-function resolved bindings used only when an entry-point-unfiltered module reuses
/// `@group/@binding` coordinates across disjoint entry points.
pub(super) struct FnScope {
    pub(super) globals: Vec<GlobalSlot>,
    pub(super) workgroup_globals: Vec<(String, Type)>,
    pub(super) private_globals: Vec<PrivateGlobal>,
    pub(super) sizes_buffer: Option<u8>,
}

/// Returns `true` if two module globals share identical `(@group, @binding)` coordinates.
pub(super) fn has_duplicate_group_binding(module: &ValidatedModule) -> bool {
    let mut seen = HashSet::new();
    for g in module.globals() {
        if let (Some(gr), Some(bi)) = (g.group, g.binding)
            && !seen.insert((gr, bi))
        {
            return true;
        }
    }
    false
}

/// Resolves per-entry-point and per-helper binding subsets for a whole-module emission whose
/// globals reuse `@group/@binding` coordinates across disjoint entry points.
pub(super) fn resolve_scoped_globals(
    module: &ValidatedModule,
    opts: &MslOptions,
) -> Result<(ResolvedGlobals, HashMap<String, FnScope>), WgslError> {
    let mut all_globals = Vec::new();
    let mut all_workgroups = Vec::new();
    let mut all_privates = Vec::new();
    let mut sized_bindings = Vec::new();
    let mut sized_indices = HashMap::new();
    for g in module.globals() {
        match g.space {
            AddressSpace::Workgroup => all_workgroups.push((g.name.clone(), g.ty.clone())),
            AddressSpace::Private => {
                let init = module
                    .ast
                    .globals
                    .iter()
                    .find(|ag| ag.name == g.name)
                    .and_then(|ag| ag.init.clone());
                all_privates.push(PrivateGlobal { name: g.name.clone(), ty: g.ty.clone(), init });
            }
            _ => {
                if g.space == AddressSpace::Storage
                    && type_is_runtime_sized(&g.ty, module)
                    && let (Some(gr), Some(bi)) = (g.group, g.binding)
                {
                    sized_indices.insert(g.name.clone(), sized_bindings.len());
                    sized_bindings.push((gr, bi));
                }
                all_globals.push(GlobalSlot {
                    name: g.name.clone(),
                    space: g.space,
                    access: g.access,
                    ty: g.ty.clone(),
                    slot: MslBindTarget::default(),
                });
            }
        }
    }
    let array_len_fns =
        if sized_bindings.is_empty() { HashSet::new() } else { collect_array_length_fns(module) };
    let sizes_buffer = (!sized_bindings.is_empty()).then_some(0);
    let resolved = ResolvedGlobals {
        globals: all_globals,
        workgroup_globals: all_workgroups,
        private_globals: all_privates,
        reachable_fns: None,
        sized_bindings,
        sized_indices,
        sizes_buffer,
        array_len_fns,
    };
    let mut scopes = HashMap::new();
    let mut helper_names = HashSet::new();
    for f in &module.ast.functions {
        if entry_stage(&f.attrs).is_some() {
            let mut ep_opts = opts.clone();
            ep_opts.entry_point = Some(f.name.clone());
            let res = resolve_globals(module, &ep_opts)?;
            scopes.insert(
                f.name.clone(),
                FnScope {
                    globals: res.globals,
                    workgroup_globals: res.workgroup_globals,
                    private_globals: res.private_globals,
                    sizes_buffer: res.sizes_buffer,
                },
            );
        } else {
            helper_names.insert(f.name.clone());
        }
    }
    scopes.extend(collect_helper_scopes(module, &resolved, &helper_names));
    Ok((resolved, scopes))
}

/// Reachable module-scope `var<private>` global and its optional AST initializer.
#[derive(Clone)]
pub(super) struct PrivateGlobal {
    pub(super) name: String,
    pub(super) ty: Type,
    pub(super) init: Option<Expr>,
}

/// Reachable module globals (with assigned Metal slots) and reachable function names.
pub(super) struct ResolvedGlobals {
    pub(super) globals: Vec<GlobalSlot>,
    pub(super) workgroup_globals: Vec<(String, Type)>,
    pub(super) private_globals: Vec<PrivateGlobal>,
    /// `Some` when `opts.entry_point` is set (transitively reachable functions from that entry
    /// point); `None` when emitting the full module.
    pub(super) reachable_fns: Option<HashSet<String>>,
    /// Reachable runtime-sized storage globals in `module.globals()` order (`(group, binding)`).
    pub(super) sized_bindings: Vec<(u32, u32)>,
    /// Maps each runtime-sized storage global name to its index in `sized_bindings`.
    pub(super) sized_indices: HashMap<String, usize>,
    /// Assigned Metal `[[buffer(N)]]` slot for `_mslBufferSizes` when `sized_bindings` is non-empty.
    pub(super) sizes_buffer: Option<u8>,
    /// Helper function names that directly or transitively invoke `arrayLength`.
    pub(super) array_len_fns: HashSet<String>,
}

/// Resolves bound and workgroup globals for `module` under `opts`.
///
/// When `opts.entry_point` is set, retains only globals and functions transitively reachable from
/// that entry point while respecting lexical local shadowing. Unmapped globals receive the lowest
/// unoccupied Metal slot per resource kind, never colliding with `opts.binding_map` or
/// `immediates_buffer` (and avoiding `max + 1` overflow past high indices such as `30`).
pub(super) fn resolve_globals(
    module: &ValidatedModule,
    opts: &MslOptions,
) -> Result<ResolvedGlobals, WgslError> {
    let (reachable_fns, reachable_globals) = match opts.entry_point.as_deref() {
        Some(ep_name) => {
            let (fns, globals) = collect_reachable(module, ep_name);
            (Some(fns), Some(globals))
        }
        None => (None, None),
    };
    let is_reachable = |name: &str| reachable_globals.as_ref().is_none_or(|rg| rg.contains(name));

    let has_imm = module
        .globals()
        .iter()
        .any(|g| g.space == AddressSpace::Immediate && is_reachable(&g.name));

    let mut occupied_buf = HashSet::new();
    let mut occupied_tex = HashSet::new();
    let mut occupied_smp = HashSet::new();
    for target in opts.binding_map.values() {
        if let Some(b) = target.buffer {
            occupied_buf.insert(b);
        }
        if let Some(t) = target.texture {
            occupied_tex.insert(t);
        }
        if let Some(s) = target.sampler {
            occupied_smp.insert(s);
        }
        if let Some((planes, params)) = target.external_texture {
            for t in planes {
                occupied_tex.insert(t);
            }
            occupied_buf.insert(params);
        }
    }
    if let Some(slot) = opts.sizes_buffer {
        occupied_buf.insert(slot);
    }

    let mut next_buf = 0u8;
    let mut next_tex = 0u8;
    let mut next_smp = 0u8;
    let imm_slot = match opts.immediates_buffer {
        Some(slot) => {
            if has_imm {
                let collides = module.globals().iter().any(|g| {
                    if !is_reachable(&g.name)
                        || matches!(
                            g.space,
                            AddressSpace::Workgroup | AddressSpace::Private | AddressSpace::Immediate
                        )
                    {
                        return false;
                    }
                    let (Some(gr), Some(bi)) = (g.group, g.binding) else {
                        return false;
                    };
                    opts.binding_map.get(&(gr, bi)).is_some_and(|t| target_uses_buffer(t, slot))
                });
                if collides {
                    return Err(WgslError::msg(format!(
                        "immediates buffer slot [[buffer({slot})]] collides with an explicit binding_map entry"
                    )));
                }
            }
            occupied_buf.insert(slot);
            slot
        }
        None if has_imm => alloc_slot(&mut next_buf, &mut occupied_buf, "buffer")?,
        None => 0,
    };

    let mut globals = Vec::new();
    let mut workgroup_globals = Vec::new();
    let mut private_globals = Vec::new();
    let mut sized_bindings = Vec::new();
    let mut sized_indices = HashMap::new();

    for g in module.globals() {
        if !is_reachable(&g.name) {
            continue;
        }
        if g.space == AddressSpace::Workgroup {
            workgroup_globals.push((g.name.clone(), g.ty.clone()));
            continue;
        }
        if g.space == AddressSpace::Private {
            let init = module
                .ast
                .globals
                .iter()
                .find(|ag| ag.name == g.name)
                .and_then(|ag| ag.init.clone());
            private_globals.push(PrivateGlobal { name: g.name.clone(), ty: g.ty.clone(), init });
            continue;
        }
        let slot = if g.space == AddressSpace::Immediate {
            MslBindTarget { buffer: Some(imm_slot), ..Default::default() }
        } else if let (Some(gr), Some(bi)) = (g.group, g.binding)
            && let Some(&explicit) = opts.binding_map.get(&(gr, bi))
        {
            explicit
        } else {
            match &g.ty {
                Type::Sampler | Type::SamplerComparison => MslBindTarget {
                    sampler: Some(alloc_slot(&mut next_smp, &mut occupied_smp, "sampler")?),
                    ..Default::default()
                },
                Type::TextureExternal => MslBindTarget {
                    external_texture: Some((
                        [
                            alloc_slot(&mut next_tex, &mut occupied_tex, "texture")?,
                            alloc_slot(&mut next_tex, &mut occupied_tex, "texture")?,
                            alloc_slot(&mut next_tex, &mut occupied_tex, "texture")?,
                        ],
                        alloc_slot(&mut next_buf, &mut occupied_buf, "buffer")?,
                    )),
                    ..Default::default()
                },
                Type::Texture2d(_)
                | Type::Texture3d(_)
                | Type::Texture2dArray(_)
                | Type::TextureCube(_)
                | Type::TextureDepth2d
                | Type::TextureStorage2d { .. } => MslBindTarget {
                    texture: Some(alloc_slot(&mut next_tex, &mut occupied_tex, "texture")?),
                    ..Default::default()
                },
                _ => {
                    let mutable =
                        g.space == AddressSpace::Storage && g.access != Some(AccessMode::Read);
                    MslBindTarget {
                        buffer: Some(alloc_slot(&mut next_buf, &mut occupied_buf, "buffer")?),
                        mutable,
                        ..Default::default()
                    }
                }
            }
        };
        if g.space == AddressSpace::Storage
            && type_is_runtime_sized(&g.ty, module)
            && let (Some(gr), Some(bi)) = (g.group, g.binding)
        {
            let idx = sized_bindings.len();
            sized_bindings.push((gr, bi));
            sized_indices.insert(g.name.clone(), idx);
        }
        globals.push(GlobalSlot {
            name: g.name.clone(),
            space: g.space,
            access: g.access,
            ty: g.ty.clone(),
            slot,
        });
    }

    let sizes_buffer = if sized_bindings.is_empty() {
        None
    } else {
        match opts.sizes_buffer {
            Some(slot) => {
                let collides = (has_imm && imm_slot == slot)
                    || globals
                        .iter()
                        .any(|g| g.space != AddressSpace::Immediate && target_uses_buffer(&g.slot, slot));
                if collides {
                    return Err(WgslError::msg(format!(
                        "sizes buffer slot [[buffer({slot})]] collides with an existing buffer binding"
                    )));
                }
                Some(slot)
            }
            None => Some(alloc_slot(&mut next_buf, &mut occupied_buf, "buffer")?),
        }
    };
    let array_len_fns =
        if sizes_buffer.is_some() { collect_array_length_fns(module) } else { HashSet::new() };

    Ok(ResolvedGlobals {
        globals,
        workgroup_globals,
        private_globals,
        reachable_fns,
        sized_bindings,
        sized_indices,
        sizes_buffer,
        array_len_fns,
    })
}

fn target_uses_buffer(target: &MslBindTarget, slot: u8) -> bool {
    target.buffer == Some(slot) || target.external_texture.is_some_and(|(_, p)| p == slot)
}

/// Returns `true` when `ty` is a runtime-sized array or a struct ending in one.
fn type_is_runtime_sized(ty: &Type, module: &ValidatedModule) -> bool {
    match ty {
        Type::Array { len: None, .. } => true,
        Type::Array { elem, .. } => type_is_runtime_sized(elem, module),
        Type::Struct(sn) => module
            .struct_layout(sn)
            .and_then(|sl| sl.fields.last())
            .is_some_and(|f| type_is_runtime_sized(&f.ty, module)),
        _ => false,
    }
}

/// Returns the set of helper function names that directly or transitively invoke `arrayLength`.
fn collect_array_length_fns(module: &ValidatedModule) -> HashSet<String> {
    let mut edges: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut needs: HashSet<&str> = HashSet::new();
    for f in &module.ast.functions {
        if entry_stage(&f.attrs).is_some() {
            continue;
        }
        let mut calls = Vec::new();
        collect_fn_calls(&f.body, &mut calls);
        if calls.contains(&"arrayLength") {
            needs.insert(f.name.as_str());
        }
        edges.insert(f.name.as_str(), calls);
    }
    loop {
        let mut changed = false;
        for (&fname, calls) in &edges {
            if !needs.contains(fname) && calls.iter().any(|c| needs.contains(c)) {
                needs.insert(fname);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    needs.into_iter().map(str::to_owned).collect()
}

pub(super) fn alloc_slot(
    cursor: &mut u8,
    occupied: &mut HashSet<u8>,
    kind: &str,
) -> Result<u8, WgslError> {
    for slot in *cursor..=u8::MAX {
        if occupied.insert(slot) {
            *cursor = slot.saturating_add(1);
            return Ok(slot);
        }
    }
    Err(WgslError::msg(format!("exhausted all 256 MSL {kind} binding slots (0..=255)")))
}

fn collect_reachable_from_fn(
    module: &ValidatedModule,
    fn_name: &str,
) -> (HashSet<String>, HashSet<String>) {
    let fns: HashMap<&str, &FnDecl> =
        module.ast.functions.iter().map(|f| (f.name.as_str(), f)).collect();
    let known_globals: HashSet<&str> =
        module.globals().iter().map(|g| g.name.as_str()).collect();
    let mut walker = ReachabilityWalker {
        fns,
        known_globals,
        visited_fns: HashSet::new(),
        reachable_globals: HashSet::new(),
        direct_callees: Vec::new(),
        follow_calls: true,
    };
    if let Some(&decl) = walker.fns.get(fn_name) {
        walker.visit_fn(decl);
    }
    (
        walker.visited_fns.into_iter().map(str::to_owned).collect(),
        walker.reachable_globals.into_iter().map(str::to_owned).collect(),
    )
}

fn collect_reachable(
    module: &ValidatedModule,
    entry_name: &str,
) -> (HashSet<String>, HashSet<String>) {
    if module.ast.functions.iter().any(|f| f.name == entry_name && entry_stage(&f.attrs).is_some())
    {
        collect_reachable_from_fn(module, entry_name)
    } else {
        (HashSet::new(), HashSet::new())
    }
}

pub(super) struct ReachabilityWalker<'a> {
    pub(super) fns: HashMap<&'a str, &'a FnDecl>,
    pub(super) known_globals: HashSet<&'a str>,
    pub(super) visited_fns: HashSet<&'a str>,
    pub(super) reachable_globals: HashSet<&'a str>,
    pub(super) direct_callees: Vec<&'a str>,
    pub(super) follow_calls: bool,
}

impl<'a> ReachabilityWalker<'a> {
    pub(super) fn visit_fn(&mut self, decl: &'a FnDecl) {
        if !self.visited_fns.insert(decl.name.as_str()) {
            return;
        }
        let mut params = HashSet::with_capacity(decl.params.len());
        for p in &decl.params {
            params.insert(p.name.as_str());
        }
        let mut scopes = vec![params];
        self.visit_block(&decl.body, &mut scopes);
    }

    pub(super) fn visit_block(&mut self, stmts: &'a [Stmt], scopes: &mut Vec<HashSet<&'a str>>) {
        scopes.push(HashSet::new());
        for stmt in stmts {
            self.visit_stmt(stmt, scopes);
        }
        scopes.pop();
    }

    fn visit_stmt(&mut self, stmt: &'a Stmt, scopes: &mut Vec<HashSet<&'a str>>) {
        match stmt {
            Stmt::Block(stmts) => self.visit_block(stmts, scopes),
            Stmt::Let { name, init, .. } | Stmt::Const { name, init, .. } => {
                self.visit_expr(init, scopes);
                insert_local(scopes, name.as_str());
            }
            Stmt::Var { name, init, .. } => {
                if let Some(init) = init {
                    self.visit_expr(init, scopes);
                }
                insert_local(scopes, name.as_str());
            }
            Stmt::Assign { lhs, rhs, .. } => {
                self.visit_expr(lhs, scopes);
                self.visit_expr(rhs, scopes);
            }
            Stmt::PhonyAssign { rhs, .. } | Stmt::Expr(rhs) => self.visit_expr(rhs, scopes),
            Stmt::IncrDecr { lhs, .. } => self.visit_expr(lhs, scopes),
            Stmt::Return { value, .. } => {
                if let Some(v) = value {
                    self.visit_expr(v, scopes);
                }
            }
            Stmt::If { cond, then_body, else_body, .. } => {
                self.visit_expr(cond, scopes);
                self.visit_block(then_body, scopes);
                if let Some(eb) = else_body {
                    self.visit_block(eb, scopes);
                }
            }
            Stmt::For { init, cond, update, body, .. } => {
                scopes.push(HashSet::new());
                if let Some(i) = init {
                    self.visit_stmt(i, scopes);
                }
                if let Some(c) = cond {
                    self.visit_expr(c, scopes);
                }
                if let Some(u) = update {
                    self.visit_stmt(u, scopes);
                }
                self.visit_block(body, scopes);
                scopes.pop();
            }
            Stmt::While { cond, body, .. } => {
                self.visit_expr(cond, scopes);
                self.visit_block(body, scopes);
            }
            Stmt::Loop { body, continuing, .. } => {
                scopes.push(HashSet::new());
                for s in body {
                    self.visit_stmt(s, scopes);
                }
                if let Some(cont) = continuing {
                    self.visit_block(cont, scopes);
                }
                scopes.pop();
            }
            Stmt::Switch { selector, cases, .. } => {
                self.visit_expr(selector, scopes);
                for case in cases {
                    for sel in &case.selectors {
                        self.visit_expr(sel, scopes);
                    }
                    self.visit_block(&case.body, scopes);
                }
            }
            Stmt::Break(_) | Stmt::Continue(_) | Stmt::Discard(_) => {}
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr, scopes: &[HashSet<&'a str>]) {
        match expr {
            Expr::Lit(_) => {}
            Expr::Ident(name) => {
                if !is_shadowed(scopes, name) && self.known_globals.contains(name.as_str()) {
                    self.reachable_globals.insert(name.as_str());
                }
            }
            Expr::Unary { expr, .. } | Expr::Member { base: expr, .. } => {
                self.visit_expr(expr, scopes);
            }
            Expr::Binary { left, right, .. } | Expr::Index { base: left, index: right } => {
                self.visit_expr(left, scopes);
                self.visit_expr(right, scopes);
            }
            Expr::Call { callee, template_args, args } => {
                for ta in template_args {
                    if let TemplateArg::Expr(e) = ta {
                        self.visit_expr(e, scopes);
                    }
                }
                for arg in args {
                    self.visit_expr(arg, scopes);
                }
                if self.follow_calls {
                    if let Some(&target) = self.fns.get(callee.as_str()) {
                        self.visit_fn(target);
                    }
                } else {
                    self.direct_callees.push(callee.as_str());
                }
            }
        }
    }
}

fn insert_local<'a>(scopes: &mut [HashSet<&'a str>], name: &'a str) {
    if let Some(top) = scopes.last_mut() {
        top.insert(name);
    }
}

fn is_shadowed(scopes: &[HashSet<&str>], name: &str) -> bool {
    scopes.iter().rev().any(|s| s.contains(name))
}

fn collect_top_level_names(module: &ValidatedModule, names: &mut HashSet<String>) {
    for g in &module.ast.globals {
        insert_name(&g.name, names);
    }
    for c in &module.ast.consts {
        insert_name(&c.name, names);
    }
    for o in &module.ast.overrides {
        insert_name(&o.name, names);
    }
    for a in &module.ast.aliases {
        insert_name(&a.name, names);
    }
    for s in &module.ast.structs {
        insert_name(&s.name, names);
    }
    for func in &module.ast.functions {
        insert_name(&func.name, names);
        if func.name == "main" {
            names.insert("main_".to_owned());
        }
    }
}

fn collect_fn_names(f: &FnDecl, names: &mut HashSet<String>) {
    for p in &f.params {
        insert_name(&p.name, names);
    }
    for stmt in &f.body {
        collect_stmt_names(stmt, names);
    }
}

/// Collects every identifier declared or referenced in `f` plus module-level globals, constants,
/// overrides, aliases, structs, and functions so synthesized `_rune_loc_*` renames never collide
/// with them.
pub(super) fn collect_used_names(module: &ValidatedModule, f: &FnDecl) -> HashSet<String> {
    let mut names = HashSet::new();
    collect_top_level_names(module, &mut names);
    collect_fn_names(f, &mut names);
    names
}

/// Collects every module-level and function-scoped identifier across `module` so synthesized
/// file-scope helper templates cannot collide with or be shadowed by user identifiers.
pub(super) fn collect_module_names(module: &ValidatedModule) -> HashSet<String> {
    let mut names = HashSet::new();
    collect_top_level_names(module, &mut names);
    for func in &module.ast.functions {
        collect_fn_names(func, &mut names);
    }
    names
}

/// Returns `base` when absent from `used`, otherwise the first `base_1`, `base_2`, ... not in
/// `used`, recording the chosen identifier so later allocations stay distinct.
pub(super) fn alloc_helper_name(used: &mut HashSet<String>, base: &str) -> String {
    if used.insert(base.to_owned()) {
        return base.to_owned();
    }
    let mut n = 1usize;
    loop {
        let candidate = format!("{base}_{n}");
        n += 1;
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
}

fn insert_name(name: &str, names: &mut HashSet<String>) {
    names.insert(name.to_owned());
    let msl = msl_ident(name);
    if msl != name {
        names.insert(msl);
    }
}

fn collect_stmt_names(stmt: &Stmt, names: &mut HashSet<String>) {
    match stmt {
        Stmt::Block(stmts) => {
            for s in stmts {
                collect_stmt_names(s, names);
            }
        }
        Stmt::Let { name, init, .. } | Stmt::Const { name, init, .. } => {
            insert_name(name, names);
            collect_expr_names(init, names);
        }
        Stmt::Var { name, init, .. } => {
            insert_name(name, names);
            if let Some(init) = init {
                collect_expr_names(init, names);
            }
        }
        Stmt::Assign { lhs, rhs, .. } => {
            collect_expr_names(lhs, names);
            collect_expr_names(rhs, names);
        }
        Stmt::PhonyAssign { rhs, .. } | Stmt::Expr(rhs) => collect_expr_names(rhs, names),
        Stmt::IncrDecr { lhs, .. } => collect_expr_names(lhs, names),
        Stmt::Return { value, .. } => {
            if let Some(v) = value {
                collect_expr_names(v, names);
            }
        }
        Stmt::If { cond, then_body, else_body, .. } => {
            collect_expr_names(cond, names);
            for s in then_body {
                collect_stmt_names(s, names);
            }
            if let Some(eb) = else_body {
                for s in eb {
                    collect_stmt_names(s, names);
                }
            }
        }
        Stmt::For { init, cond, update, body, .. } => {
            if let Some(i) = init {
                collect_stmt_names(i, names);
            }
            if let Some(c) = cond {
                collect_expr_names(c, names);
            }
            if let Some(u) = update {
                collect_stmt_names(u, names);
            }
            for s in body {
                collect_stmt_names(s, names);
            }
        }
        Stmt::While { cond, body, .. } => {
            collect_expr_names(cond, names);
            for s in body {
                collect_stmt_names(s, names);
            }
        }
        Stmt::Loop { body, continuing, .. } => {
            for s in body {
                collect_stmt_names(s, names);
            }
            if let Some(cont) = continuing {
                for s in cont {
                    collect_stmt_names(s, names);
                }
            }
        }
        Stmt::Switch { selector, cases, .. } => {
            collect_expr_names(selector, names);
            for case in cases {
                for sel in &case.selectors {
                    collect_expr_names(sel, names);
                }
                for s in &case.body {
                    collect_stmt_names(s, names);
                }
            }
        }
        Stmt::Break(_) | Stmt::Continue(_) | Stmt::Discard(_) => {}
    }
}

fn collect_expr_names(expr: &Expr, names: &mut HashSet<String>) {
    match expr {
        Expr::Lit(_) => {}
        Expr::Ident(name) => insert_name(name, names),
        Expr::Unary { expr, .. } | Expr::Member { base: expr, .. } => {
            collect_expr_names(expr, names);
        }
        Expr::Binary { left, right, .. } | Expr::Index { base: left, index: right } => {
            collect_expr_names(left, names);
            collect_expr_names(right, names);
        }
        Expr::Call { callee, template_args, args } => {
            insert_name(callee, names);
            for ta in template_args {
                if let TemplateArg::Expr(e) = ta {
                    collect_expr_names(e, names);
                }
            }
            for arg in args {
                collect_expr_names(arg, names);
            }
        }
    }
}
