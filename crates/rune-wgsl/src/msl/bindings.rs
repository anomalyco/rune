//! Entry-point global reachability analysis and collision-free Metal binding slot allocation.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::helper_scope::collect_helper_scopes;
use super::helpers::{entry_stage, msl_ident};
use super::{GlobalSlot, MslBindTarget, MslOptions};
use crate::WgslError;
use crate::ast::*;
use crate::check::{GlobalBindingInfo, Type, ValidatedModule};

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
    let has_entry = module.ast.functions.iter().any(|f| entry_stage(&f.attrs).is_some());
    let mut ctx = SharedContext::new(module, opts, has_entry);
    let mut resolved = partition_globals(module, &ctx, false, |_| Ok(MslBindTarget::default()))?;
    if !resolved.sized_bindings.is_empty() {
        resolved.array_len_fns = collect_array_length_fns(module);
        resolved.sizes_buffer = Some(0);
    }
    let (mut scopes, mut helper_names) = (HashMap::new(), HashSet::new());
    for f in &module.ast.functions {
        if entry_stage(&f.attrs).is_some() {
            let r = resolve_globals_inner(module, opts, Some(f.name.as_str()), false, &mut ctx)?;
            scopes.insert(
                f.name.clone(),
                FnScope {
                    globals: r.globals, workgroup_globals: r.workgroup_globals,
                    private_globals: r.private_globals, sizes_buffer: r.sizes_buffer,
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
    let entry_point = opts.entry_point.as_deref();
    let build_walker = entry_point.is_some_and(|name| {
        module.ast.functions.iter().any(|f| f.name == name && entry_stage(&f.attrs).is_some())
    });
    let mut ctx = SharedContext::new(module, opts, build_walker);
    resolve_globals_inner(module, opts, entry_point, true, &mut ctx)
}

fn resolve_globals_inner(
    module: &ValidatedModule,
    opts: &MslOptions,
    entry_point: Option<&str>,
    need_array_len_fns: bool,
    ctx: &mut SharedContext<'_>,
) -> Result<ResolvedGlobals, WgslError> {
    let has_ep = entry_point.is_some();
    if let Some(ep_name) = entry_point && let Some(walker) = &mut ctx.walker {
        walker.visited_fns.clear();
        walker.reachable_globals.clear();
        if let Some(&decl) = walker.fns.get(ep_name) { walker.visit_fn(decl); }
    }
    let has_imm = module.globals().iter().any(|g| {
        g.space == AddressSpace::Immediate && ctx.is_reachable(has_ep, &g.name)
    });

    let mut slots = ctx.base_slots;
    let imm_slot = match opts.immediates_buffer {
        Some(slot) => {
            let collides = has_imm && module.globals().iter().any(|g| {
                ctx.is_reachable(has_ep, &g.name)
                    && !matches!(
                        g.space,
                        AddressSpace::Workgroup | AddressSpace::Private | AddressSpace::Immediate
                    )
                    && g.group
                        .zip(g.binding)
                        .and_then(|k| opts.binding_map.get(&k))
                        .is_some_and(|t| target_uses_buffer(t, slot))
            });
            if collides {
                return Err(WgslError::msg(format!(
                    "immediates buffer slot [[buffer({slot})]] collides with an explicit binding_map entry"
                )));
            }
            slots.buf.insert(slot);
            slot
        }
        None if has_imm => slots.alloc_buf()?,
        None => 0,
    };

    let mut resolved = partition_globals(module, ctx, has_ep, |g| {
        if g.space == AddressSpace::Immediate {
            Ok(MslBindTarget { buffer: Some(imm_slot), ..Default::default() })
        } else if let (Some(gr), Some(bi)) = (g.group, g.binding)
            && let Some(&explicit) = opts.binding_map.get(&(gr, bi))
        {
            Ok(explicit)
        } else {
            alloc_global_slot(g, &mut slots)
        }
    })?;

    if !resolved.sized_bindings.is_empty() {
        resolved.sizes_buffer = Some(match opts.sizes_buffer {
            Some(slot) => {
                let collides = (has_imm && imm_slot == slot)
                    || resolved.globals.iter().any(|g| {
                        g.space != AddressSpace::Immediate && target_uses_buffer(&g.slot, slot)
                    });
                if collides {
                    return Err(WgslError::msg(format!(
                        "sizes buffer slot [[buffer({slot})]] collides with an existing buffer binding"
                    )));
                }
                slot
            }
            None => slots.alloc_buf()?,
        });
        if need_array_len_fns { resolved.array_len_fns = collect_array_length_fns(module); }
    }
    if has_ep {
        resolved.reachable_fns = Some(ctx.walker.as_ref().map_or_default(|w| {
            w.visited_fns.iter().copied().map(str::to_owned).collect::<HashSet<String>>()
        }));
    }
    Ok(resolved)
}

fn partition_globals(
    module: &ValidatedModule,
    ctx: &SharedContext<'_>,
    filter: bool,
    mut slot_for: impl FnMut(&GlobalBindingInfo) -> Result<MslBindTarget, WgslError>,
) -> Result<ResolvedGlobals, WgslError> {
    let (mut globals, mut workgroup_globals, mut private_globals) = (Vec::new(), Vec::new(), Vec::new());
    let (mut sized_bindings, mut sized_indices) = (Vec::new(), HashMap::new());
    for g in module.globals() {
        if !ctx.is_reachable(filter, &g.name) { continue; }
        match g.space {
            AddressSpace::Workgroup => workgroup_globals.push((g.name.clone(), g.ty.clone())),
            AddressSpace::Private => {
                let init = ctx.private_inits.get(g.name.as_str()).copied().flatten().cloned();
                private_globals.push(PrivateGlobal { name: g.name.clone(), ty: g.ty.clone(), init });
            }
            _ => {
                let slot = slot_for(g)?;
                if g.space == AddressSpace::Storage && type_is_runtime_sized(&g.ty, module)
                    && let (Some(gr), Some(bi)) = (g.group, g.binding)
                {
                    sized_indices.insert(g.name.clone(), sized_bindings.len());
                    sized_bindings.push((gr, bi));
                }
                globals.push(GlobalSlot {
                    name: g.name.clone(), space: g.space, access: g.access, ty: g.ty.clone(), slot,
                });
            }
        }
    }
    Ok(ResolvedGlobals {
        globals, workgroup_globals, private_globals, reachable_fns: None,
        sized_bindings, sized_indices, sizes_buffer: None, array_len_fns: HashSet::new(),
    })
}

/// Reusable per-module indices and stack-allocated base slot masks shared across entry points.
struct SharedContext<'a> {
    walker: Option<ReachabilityWalker<'a>>,
    private_inits: HashMap<&'a str, Option<&'a Expr>>,
    base_slots: SlotPools,
}

impl<'a> SharedContext<'a> {
    fn new(module: &'a ValidatedModule, opts: &MslOptions, build_walker: bool) -> Self {
        let walker = build_walker.then(|| ReachabilityWalker {
            fns: module.ast.functions.iter().map(|f| (f.name.as_str(), f)).collect(),
            known_globals: module.globals().iter().map(|g| g.name.as_str()).collect(),
            visited_fns: HashSet::new(), reachable_globals: HashSet::new(),
            direct_callees: Vec::new(), follow_calls: true,
        });
        let mut private_inits = HashMap::new();
        if module.globals().iter().any(|g| g.space == AddressSpace::Private) {
            private_inits.reserve(module.ast.globals.len());
            for ag in &module.ast.globals {
                // First match wins to match `module.ast.globals.iter().find(...)`.
                private_inits.entry(ag.name.as_str()).or_insert(ag.init.as_ref());
            }
        }
        Self { walker, private_inits, base_slots: SlotPools::from_opts(opts) }
    }

    fn is_reachable(&self, filter: bool, name: &str) -> bool {
        !filter || self.walker.as_ref().is_some_and(|w| w.reachable_globals.contains(name))
    }
}

/// 256-bit stack-allocated occupancy set covering Metal binding slots `0..=255`.
#[derive(Clone, Copy, Default)]
struct SlotSet([u64; 4]);

impl SlotSet {
    fn insert(&mut self, slot: u8) { self.0[(slot >> 6) as usize] |= 1u64 << (slot & 63); }

    fn alloc(&mut self, cursor: &mut u8, kind: &str) -> Result<u8, WgslError> {
        let (start, first_word) = (*cursor, (*cursor >> 6) as usize);
        for word_idx in first_word..4 {
            let mut free = !self.0[word_idx];
            if word_idx == first_word { free &= u64::MAX << (start & 63); }
            if free != 0 {
                let bit = free.trailing_zeros();
                self.0[word_idx] |= 1u64 << bit;
                let slot = ((word_idx as u8) << 6) | (bit as u8);
                *cursor = slot.saturating_add(1);
                return Ok(slot);
            }
        }
        Err(WgslError::msg(format!("exhausted all 256 MSL {kind} binding slots (0..=255)")))
    }
}

#[derive(Clone, Copy, Default)]
struct SlotPools {
    buf: SlotSet,
    tex: SlotSet,
    smp: SlotSet,
    next_buf: u8,
    next_tex: u8,
    next_smp: u8,
}

impl SlotPools {
    fn from_opts(opts: &MslOptions) -> Self {
        let mut s = Self::default();
        for target in opts.binding_map.values() {
            if let Some(b) = target.buffer { s.buf.insert(b); }
            if let Some(t) = target.texture { s.tex.insert(t); }
            if let Some(smp) = target.sampler { s.smp.insert(smp); }
            if let Some((planes, params)) = target.external_texture {
                for t in planes { s.tex.insert(t); }
                s.buf.insert(params);
            }
        }
        if let Some(slot) = opts.sizes_buffer { s.buf.insert(slot); }
        s
    }

    fn alloc_buf(&mut self) -> Result<u8, WgslError> { self.buf.alloc(&mut self.next_buf, "buffer") }
    fn alloc_tex(&mut self) -> Result<u8, WgslError> { self.tex.alloc(&mut self.next_tex, "texture") }
    fn alloc_smp(&mut self) -> Result<u8, WgslError> { self.smp.alloc(&mut self.next_smp, "sampler") }
}

fn alloc_global_slot(g: &GlobalBindingInfo, slots: &mut SlotPools) -> Result<MslBindTarget, WgslError> {
    let mut target = MslBindTarget::default();
    match &g.ty {
        Type::Sampler | Type::SamplerComparison => target.sampler = Some(slots.alloc_smp()?),
        Type::TextureExternal => {
            target.external_texture =
                Some(([slots.alloc_tex()?, slots.alloc_tex()?, slots.alloc_tex()?], slots.alloc_buf()?));
        }
        Type::Texture2d(_) | Type::Texture3d(_) | Type::Texture2dArray(_)
        | Type::TextureCube(_) | Type::TextureDepth2d | Type::TextureStorage2d { .. } => {
            target.texture = Some(slots.alloc_tex()?);
        }
        _ => {
            target.buffer = Some(slots.alloc_buf()?);
            target.mutable = g.space == AddressSpace::Storage && g.access != Some(AccessMode::Read);
        }
    }
    Ok(target)
}

fn target_uses_buffer(target: &MslBindTarget, slot: u8) -> bool {
    target.buffer == Some(slot) || target.external_texture.is_some_and(|(_, p)| p == slot)
}

/// Returns `true` when `ty` is a runtime-sized array or a struct ending in one.
fn type_is_runtime_sized(ty: &Type, module: &ValidatedModule) -> bool {
    let mut cur = ty;
    let mut seen = HashSet::<&str>::new();
    loop {
        match cur {
            Type::Array { len: None, .. } => return true,
            Type::Array { elem, .. } => cur = elem,
            Type::Struct(sn) if seen.insert(sn.as_str()) => {
                let Some(last) = module.struct_layout(sn).and_then(|sl| sl.fields.last()) else {
                    return false;
                };
                cur = &last.ty;
            }
            _ => return false,
        }
    }
}

/// Returns the set of helper function names that directly or transitively invoke `arrayLength`.
fn collect_array_length_fns(module: &ValidatedModule) -> HashSet<String> {
    let mut fn_idx = HashMap::<&str, u32>::new();
    let mut helpers = Vec::<&FnDecl>::new();
    let mut visited = Vec::<bool>::new();
    let (mut queue, mut calls) = (Vec::<u32>::new(), Vec::<&str>::new());
    for f in &module.ast.functions {
        if entry_stage(&f.attrs).is_some() { continue; }
        if let Some(&id) = fn_idx.get(f.name.as_str()) {
            let i = id as usize;
            // Preserve `needs` union on duplicate names before last-wins body overwrite.
            if !visited[i] {
                calls.clear();
                collect_fn_calls(&helpers[i].body, &mut calls);
                if calls.contains(&"arrayLength") { visited[i] = true; queue.push(id); }
            }
            helpers[i] = f;
        } else {
            fn_idx.insert(f.name.as_str(), helpers.len() as u32);
            helpers.push(f);
            visited.push(false);
        }
    }
    let n = helpers.len();
    if n == 0 { return HashSet::new(); }
    // `+ 2` sentinel lets in-place scatter write via `rev_offs[callee + 1]` and leave final ranges.
    let (mut rev_offs, mut raw_edges) = (vec![0usize; n + 2], Vec::<(u32, u32)>::new());
    for (caller, &f) in helpers.iter().enumerate() {
        if visited[caller] { continue; }
        calls.clear();
        collect_fn_calls(&f.body, &mut calls);
        if calls.contains(&"arrayLength") { visited[caller] = true; queue.push(caller as u32); continue; }
        for &callee in &calls {
            if let Some(&callee_id) = fn_idx.get(callee) && callee_id as usize != caller {
                rev_offs[callee_id as usize + 2] += 1;
                raw_edges.push((callee_id, caller as u32));
            }
        }
    }
    if queue.is_empty() { return HashSet::new(); }
    if !raw_edges.is_empty() {
        for i in 1..=n { rev_offs[i + 1] += rev_offs[i]; }
        let mut rev_callers = vec![0u32; raw_edges.len()];
        for (callee_id, caller_id) in raw_edges {
            let slot = &mut rev_offs[callee_id as usize + 1];
            rev_callers[*slot] = caller_id;
            *slot += 1;
        }
        let mut head = 0usize;
        while head < queue.len() {
            let cur = queue[head] as usize;
            head += 1;
            for &caller_id in &rev_callers[rev_offs[cur]..rev_offs[cur + 1]] {
                let c = caller_id as usize;
                if !visited[c] { visited[c] = true; queue.push(caller_id); }
            }
        }
    }
    queue.into_iter().map(|id| helpers[id as usize].name.clone()).collect()
}

#[cfg(test)]
pub(super) fn alloc_slot(
    cursor: &mut u8,
    occupied: &mut HashSet<u8>,
    kind: &str,
) -> Result<u8, WgslError> {
    let mut set = SlotSet::default();
    for &slot in &*occupied { set.insert(slot); }
    let slot = set.alloc(cursor, kind)?;
    occupied.insert(slot);
    Ok(slot)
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
