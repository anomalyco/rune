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
        let mut locals = Vec::new();
        for p in &decl.params {
            self.bind_local(p.name.as_str(), &mut locals);
        }
        self.visit_block(&decl.body, &mut locals);
    }

    fn bind_local(&self, name: &'a str, locals: &mut Vec<&'a str>) {
        // Only names matching a tracked global can affect `Expr::Ident` reachability; keeping
        // them deduplicated avoids heap growth for non-shadowing locals and nested shadows.
        if self.known_globals.contains(name) && !locals.contains(&name) {
            locals.push(name);
        }
    }

    pub(super) fn visit_block(&mut self, stmts: &'a [Stmt], locals: &mut Vec<&'a str>) {
        let mark = locals.len();
        for stmt in stmts {
            self.visit_stmt(stmt, locals);
        }
        locals.truncate(mark);
    }

    fn visit_stmt(&mut self, stmt: &'a Stmt, locals: &mut Vec<&'a str>) {
        match stmt {
            Stmt::Block(stmts) => self.visit_block(stmts, locals),
            Stmt::Let { name, init, .. } | Stmt::Const { name, init, .. } => {
                self.visit_expr(init, locals);
                self.bind_local(name.as_str(), locals);
            }
            Stmt::Var { name, init, .. } => {
                if let Some(init) = init {
                    self.visit_expr(init, locals);
                }
                self.bind_local(name.as_str(), locals);
            }
            Stmt::Assign { lhs, rhs, .. } => {
                self.visit_expr(lhs, locals);
                self.visit_expr(rhs, locals);
            }
            Stmt::PhonyAssign { rhs, .. } | Stmt::Expr(rhs) => self.visit_expr(rhs, locals),
            Stmt::IncrDecr { lhs, .. } => self.visit_expr(lhs, locals),
            Stmt::Return { value, .. } => {
                if let Some(v) = value {
                    self.visit_expr(v, locals);
                }
            }
            Stmt::If { cond, then_body, else_body, .. } => {
                self.visit_expr(cond, locals);
                self.visit_block(then_body, locals);
                if let Some(eb) = else_body {
                    self.visit_block(eb, locals);
                }
            }
            Stmt::For { init, cond, update, body, .. } => {
                let mark = locals.len();
                if let Some(i) = init {
                    self.visit_stmt(i, locals);
                }
                if let Some(c) = cond {
                    self.visit_expr(c, locals);
                }
                if let Some(u) = update {
                    self.visit_stmt(u, locals);
                }
                self.visit_block(body, locals);
                locals.truncate(mark);
            }
            Stmt::While { cond, body, .. } => {
                self.visit_expr(cond, locals);
                self.visit_block(body, locals);
            }
            Stmt::Loop { body, continuing, .. } => {
                let mark = locals.len();
                for s in body {
                    self.visit_stmt(s, locals);
                }
                if let Some(cont) = continuing {
                    self.visit_block(cont, locals);
                }
                locals.truncate(mark);
            }
            Stmt::Switch { selector, cases, .. } => {
                self.visit_expr(selector, locals);
                for case in cases {
                    for sel in &case.selectors {
                        self.visit_expr(sel, locals);
                    }
                    self.visit_block(&case.body, locals);
                }
            }
            Stmt::Break(_) | Stmt::Continue(_) | Stmt::Discard(_) => {}
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr, locals: &[&'a str]) {
        match expr {
            Expr::Lit(_) => {}
            Expr::Ident(name) => {
                let key = name.as_str();
                if self.known_globals.contains(key) && !locals.contains(&key) {
                    self.reachable_globals.insert(key);
                }
            }
            Expr::Unary { expr, .. } | Expr::Member { base: expr, .. } => {
                self.visit_expr(expr, locals);
            }
            Expr::Binary { left, right, .. } | Expr::Index { base: left, index: right } => {
                self.visit_expr(left, locals);
                self.visit_expr(right, locals);
            }
            Expr::Call { callee, template_args, args } => {
                for ta in template_args {
                    if let TemplateArg::Expr(e) = ta {
                        self.visit_expr(e, locals);
                    }
                }
                for arg in args {
                    self.visit_expr(arg, locals);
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

/// Collects module-scope declaration names into `names` and returns whether any declaration
/// attribute, type expression, or module-scope initializer calls `sign`.
pub(super) fn collect_top_level_names(
    module: &ValidatedModule,
    names: &mut HashSet<String>,
) -> bool {
    let (mut scan, ast) = (NameScan { names: None, calls_sign: false }, &module.ast);
    for g in &ast.globals {
        insert_name(&g.name, names);
        scan.attrs_sign(&g.attrs);
        scan.opt_sign(g.ty.as_ref(), g.init.as_ref());
    }
    for c in &ast.consts {
        insert_name(&c.name, names);
        scan.opt_sign(c.ty.as_ref(), Some(&c.init));
    }
    for o in &ast.overrides {
        insert_name(&o.name, names);
        scan.attrs_sign(&o.attrs);
        scan.opt_sign(o.ty.as_ref(), o.init.as_ref());
    }
    for a in &ast.aliases {
        insert_name(&a.name, names);
        scan.type_sign(&a.ty);
    }
    for s in &ast.structs {
        insert_name(&s.name, names);
        for fl in &s.fields { scan.attrs_sign(&fl.attrs); scan.type_sign(&fl.ty); }
    }
    for func in &ast.functions {
        insert_name(&func.name, names);
        if func.name == "main" { names.insert("main_".to_owned()); }
        scan.attrs_sign(&func.attrs);
        for p in &func.params { scan.attrs_sign(&p.attrs); scan.type_sign(&p.ty); }
        scan.attrs_sign(&func.return_attrs);
        scan.opt_sign(func.return_ty.as_ref(), None);
    }
    scan.calls_sign
}

/// Appends every identifier declared or referenced in `f` to `names` (without scanning types).
pub(super) fn collect_fn_names(f: &FnDecl, names: &mut HashSet<String>) {
    collect_fn_names_with(f, names, true);
}

fn collect_fn_names_with(f: &FnDecl, names: &mut HashSet<String>, calls_sign: bool) -> bool {
    for p in &f.params { insert_name(&p.name, names); }
    let mut scan = NameScan { names: Some(names), calls_sign };
    scan.block(&f.body);
    scan.calls_sign
}

/// Collects every module-level and function-scoped identifier across `module` (seeded from
/// `top_names`) and returns `(names, calls_sign)` fused over all function bodies.
pub(super) fn collect_module_names(
    module: &ValidatedModule,
    top_names: &HashSet<String>,
    mut calls_sign: bool,
) -> (HashSet<String>, bool) {
    let mut names = top_names.clone();
    for func in &module.ast.functions {
        calls_sign = collect_fn_names_with(func, &mut names, calls_sign);
    }
    (names, calls_sign)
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

struct NameScan<'a> {
    names: Option<&'a mut HashSet<String>>,
    calls_sign: bool,
}

impl NameScan<'_> {
    fn insert(&mut self, name: &str) {
        if let Some(names) = &mut self.names { insert_name(name, names); }
    }

    fn opt_sign(&mut self, ty: Option<&TypeExpr>, expr: Option<&Expr>) {
        if self.calls_sign { return; }
        if let Some(t) = ty { self.type_sign(t); }
        if let Some(e) = expr { self.expr_sign(e); }
    }

    fn attrs_sign(&mut self, attrs: &[Attribute]) {
        if self.calls_sign { return; }
        for arg in attrs.iter().flat_map(|a| &a.args) {
            if let AttrArg::Expr(e) = arg { self.expr_sign(e); }
        }
    }

    fn type_sign(&mut self, ty: &TypeExpr) {
        if !self.calls_sign && let TypeExpr::Template { args, .. } = ty {
            for arg in args {
                match arg {
                    TemplateArg::Type(t) => self.type_sign(t),
                    TemplateArg::Expr(e) => self.expr_sign(e),
                }
            }
        }
    }

    fn expr_sign(&mut self, expr: &Expr) {
        if !self.calls_sign {
            let mut sub = NameScan { names: None, calls_sign: false };
            sub.expr(expr);
            self.calls_sign = sub.calls_sign;
        }
    }

    fn block(&mut self, stmts: &[Stmt]) {
        for s in stmts { self.stmt(s); }
    }

    fn stmt(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Block(stmts) => self.block(stmts),
            Stmt::Let { name, ty, init, .. } | Stmt::Const { name, ty, init, .. } => {
                self.insert(name);
                if let Some(ty) = ty { self.type_sign(ty); }
                self.expr(init);
            }
            Stmt::Var { name, ty, init, .. } => {
                self.insert(name);
                if let Some(ty) = ty { self.type_sign(ty); }
                if let Some(init) = init { self.expr(init); }
            }
            Stmt::Assign { lhs, rhs, .. } => { self.expr(lhs); self.expr(rhs); }
            Stmt::PhonyAssign { rhs, .. } | Stmt::Expr(rhs) => self.expr(rhs),
            Stmt::IncrDecr { lhs, .. } => self.expr(lhs),
            Stmt::Return { value, .. } => {
                if let Some(v) = value { self.expr(v); }
            }
            Stmt::If { cond, then_body, else_body, .. } => {
                self.expr(cond);
                self.block(then_body);
                if let Some(eb) = else_body { self.block(eb); }
            }
            Stmt::For { init, cond, update, body, .. } => {
                if let Some(i) = init { self.stmt(i); }
                if let Some(c) = cond { self.expr(c); }
                if let Some(u) = update { self.stmt(u); }
                self.block(body);
            }
            Stmt::While { cond, body, .. } => { self.expr(cond); self.block(body); }
            Stmt::Loop { body, continuing, .. } => {
                self.block(body);
                if let Some(cont) = continuing { self.block(cont); }
            }
            Stmt::Switch { selector, cases, .. } => {
                self.expr(selector);
                for case in cases {
                    for sel in &case.selectors { self.expr(sel); }
                    self.block(&case.body);
                }
            }
            Stmt::Break(_) | Stmt::Continue(_) | Stmt::Discard(_) => {}
        }
    }

    fn expr(&mut self, expr: &Expr) {
        if self.names.is_none() && self.calls_sign { return; }
        match expr {
            Expr::Lit(_) => {}
            Expr::Ident(name) => self.insert(name),
            Expr::Unary { expr, .. } | Expr::Member { base: expr, .. } => self.expr(expr),
            Expr::Binary { left, right, .. } | Expr::Index { base: left, index: right } => {
                self.expr(left);
                self.expr(right);
            }
            Expr::Call { callee, template_args, args } => {
                if !self.calls_sign && callee == "sign" { self.calls_sign = true; }
                if let Some(names) = &mut self.names {
                    insert_name(callee, names);
                } else if self.calls_sign {
                    return;
                }
                for ta in template_args {
                    match ta {
                        TemplateArg::Expr(e) => self.expr(e),
                        TemplateArg::Type(t) => self.type_sign(t),
                    }
                }
                for arg in args { self.expr(arg); }
            }
        }
    }
}
