//! Entry-point global reachability analysis and collision-free Metal binding slot allocation.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::helpers::entry_stage;
use super::{GlobalSlot, MslBindTarget, MslOptions};
use crate::wgsl::WgslError;
use crate::wgsl::ast::*;
use crate::wgsl::check::{Type, ValidatedModule};

/// Reachable module globals (with assigned Metal slots) and reachable function names.
pub(super) struct ResolvedGlobals {
    pub(super) globals: Vec<GlobalSlot>,
    pub(super) workgroup_globals: Vec<(String, Type)>,
    /// `Some` when `opts.entry_point` is set (transitively reachable functions from that entry
    /// point); `None` when emitting the full module.
    pub(super) reachable_fns: Option<HashSet<String>>,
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
                    opts.binding_map.get(&(gr, bi)).is_some_and(|t| t.buffer == Some(slot))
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

    for g in module.globals() {
        if !is_reachable(&g.name) {
            continue;
        }
        if g.space == AddressSpace::Workgroup {
            workgroup_globals.push((g.name.clone(), g.ty.clone()));
            continue;
        }
        if g.space == AddressSpace::Private {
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
        globals.push(GlobalSlot {
            name: g.name.clone(),
            space: g.space,
            access: g.access,
            ty: g.ty.clone(),
            slot,
        });
    }

    Ok(ResolvedGlobals { globals, workgroup_globals, reachable_fns })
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

fn collect_reachable(
    module: &ValidatedModule,
    entry_name: &str,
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
    };
    if let Some(entry) = module
        .ast
        .functions
        .iter()
        .find(|f| f.name == entry_name && entry_stage(&f.attrs).is_some())
    {
        walker.visit_fn(entry);
    }
    (walker.visited_fns, walker.reachable_globals)
}

struct ReachabilityWalker<'a> {
    fns: HashMap<&'a str, &'a FnDecl>,
    known_globals: HashSet<&'a str>,
    visited_fns: HashSet<String>,
    reachable_globals: HashSet<String>,
}

impl<'a> ReachabilityWalker<'a> {
    fn visit_fn(&mut self, decl: &'a FnDecl) {
        if !self.visited_fns.insert(decl.name.clone()) {
            return;
        }
        let mut params = HashSet::with_capacity(decl.params.len());
        for p in &decl.params {
            params.insert(p.name.as_str());
        }
        let mut scopes = vec![params];
        self.visit_block(&decl.body, &mut scopes);
    }

    fn visit_block(&mut self, stmts: &'a [Stmt], scopes: &mut Vec<HashSet<&'a str>>) {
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
                self.visit_block(body, scopes);
                if let Some(cont) = continuing {
                    self.visit_block(cont, scopes);
                }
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
                    self.reachable_globals.insert(name.clone());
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
                if let Some(&target) = self.fns.get(callee.as_str()) {
                    self.visit_fn(target);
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
