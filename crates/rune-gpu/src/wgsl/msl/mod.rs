//! Zero-dependency WGSL -> MSL 2.3–3.1 translator matching `crates/rune-gpu/src/metal/layout.rs`.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use super::ast::*;
use super::check::{Scalar, Type, ValidatedModule};
#[cfg(test)]
mod batch1_tests;
#[cfg(test)]
mod binding_tests;
mod bindings;
mod helpers;
mod stage_in;
mod texture;
use bindings::{PrivateGlobal, ResolvedGlobals, collect_used_names, resolve_globals};
use helpers::*;
use stage_in::{expr_contains_call, resolve_struct_name};
use super::{WgslError, WgslStage};

/// Metal slot assignment for one `@group/@binding` resource.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MslBindTarget {
    pub buffer: Option<u8>,
    pub texture: Option<u8>,
    pub sampler: Option<u8>,
    pub mutable: bool,
}

/// Options controlling WGSL -> MSL translation.
#[derive(Clone, Debug, Default)]
pub struct MslOptions {
    /// Optional explicit `(group, binding) -> MslBindTarget` map matching `metal/layout.rs`.
    /// Unmapped bindings receive sequential slots per resource kind.
    pub binding_map: BTreeMap<(u32, u32), MslBindTarget>,
    /// Optional buffer slot for `var<immediate>` (defaults to buffer 0 if present).
    pub immediates_buffer: Option<u8>,
    /// Optional `override` constant values (`name -> f64`).
    pub overrides: BTreeMap<String, f64>,
    /// Optional single entry point to emit (all entry points emitted when `None`).
    pub entry_point: Option<String>,
}

/// Translated MSL source + metadata.
#[derive(Clone, Debug)]
pub struct MslOutput {
    pub source: String,
    pub entry_points: Vec<(String, WgslStage, [u32; 3])>,
}

pub fn emit_msl(module: &ValidatedModule, opts: &MslOptions) -> Result<MslOutput, WgslError> {
    let mut w = MslWriter::new(module, opts)?;
    w.write_module()?;
    let eps = module
        .entry_points()
        .iter()
        .filter(|e| opts.entry_point.as_deref().is_none_or(|n| n == e.name))
        .map(|e| (msl_fn_name(&e.name, true), e.stage, e.workgroup_size))
        .collect();
    Ok(MslOutput { source: w.out, entry_points: eps })
}

#[derive(Clone)]
pub(super) struct GlobalSlot {
    pub(super) name: String,
    pub(super) space: AddressSpace,
    pub(super) access: Option<AccessMode>,
    pub(super) ty: Type,
    pub(super) slot: MslBindTarget,
}

pub(super) struct MslWriter<'a> {
    pub(super) module: &'a ValidatedModule,
    opts: &'a MslOptions,
    pub(super) out: String,
    pub(super) globals: Vec<GlobalSlot>,
    workgroup_globals: Vec<(String, Type)>,
    private_globals: Vec<PrivateGlobal>,
    private_arg_names: HashMap<String, String>,
    helper_names: HashSet<String>,
    pub(super) struct_names: HashSet<String>,
    pub(super) io_structs: HashMap<String, WgslStage>,
    pub(super) frag_out_structs: HashSet<String>,
    pub(super) buffer_structs: HashSet<String>,
    pub(super) uniform_only_structs: HashSet<String>,
    pub(super) shared_uniform_structs: HashSet<String>,
    pub(super) locals: HashMap<String, Option<Type>>,
    pub(super) local_tys: HashMap<String, Type>,
    pub(super) local_ast_tys: HashMap<String, TypeExpr>,
    /// Emitted parameter, global-parameter, and top-level `threadgroup` names for the active fn.
    pub(super) param_names: HashSet<String>,
    /// All module-level and active-function identifier names (plus synthesized renames) to avoid.
    pub(super) used_names: HashSet<String>,
    /// Lexical rename map (`wgsl_name -> msl_name`) for locals that shadow `param_names`.
    renames: HashMap<String, String>,
    rename_counter: usize,
    /// Stack tracking loop/switch nesting for WGSL `continuing` block propagation on `continue`.
    continuing_stack: Vec<LoopFrame>,
}

impl<'a> MslWriter<'a> {
    fn new(module: &'a ValidatedModule, opts: &'a MslOptions) -> Result<Self, WgslError> {
        let ResolvedGlobals { globals, workgroup_globals, private_globals, reachable_fns } =
            resolve_globals(module, opts)?;

        let struct_names = module.structs().keys().cloned().collect();
        let mut helper_names = HashSet::new();
        let mut io_structs = HashMap::new();
        let mut frag_out_structs = HashSet::new();
        for f in &module.ast.functions {
            let stage = entry_stage(&f.attrs);
            if let Some(st) = stage {
                for p in &f.params {
                    if let Some(sn) = resolve_struct_name(module, &p.ty) {
                        io_structs.insert(sn, st);
                    }
                }
                if st == WgslStage::Fragment
                    && let Some(rt) = &f.return_ty
                    && let Some(sn) = resolve_struct_name(module, rt)
                {
                    frag_out_structs.insert(sn);
                }
            } else if reachable_fns.as_ref().is_none_or(|rf| rf.contains(&f.name)) {
                helper_names.insert(f.name.clone());
            }
        }

        let mut uniform_structs = HashSet::new();
        let mut storage_structs = HashSet::new();
        let mut buffer_structs = HashSet::new();
        for g in module.globals() {
            match g.space {
                AddressSpace::Uniform => {
                    collect_buffer_structs_for(&g.ty, module, true, &mut uniform_structs);
                    collect_buffer_structs_for(&g.ty, module, true, &mut buffer_structs);
                }
                AddressSpace::Storage | AddressSpace::Immediate => {
                    collect_buffer_structs_for(&g.ty, module, false, &mut storage_structs);
                    collect_buffer_structs_for(&g.ty, module, false, &mut buffer_structs);
                }
                _ => {}
            }
        }
        let mut uniform_only_structs = HashSet::new();
        let mut shared_uniform_structs = HashSet::new();
        for sn in &uniform_structs {
            if msl_struct_needs_uniform_variant(sn, module, &mut HashSet::new()) {
                if storage_structs.contains(sn) || io_structs.contains_key(sn) {
                    shared_uniform_structs.insert(sn.clone());
                } else {
                    uniform_only_structs.insert(sn.clone());
                }
            }
        }
        Ok(Self {
            module,
            opts,
            out: String::with_capacity(4096),
            globals,
            workgroup_globals,
            private_globals,
            private_arg_names: HashMap::new(),
            helper_names,
            struct_names,
            io_structs,
            frag_out_structs,
            buffer_structs,
            uniform_only_structs,
            shared_uniform_structs,
            locals: HashMap::new(),
            local_tys: HashMap::new(),
            local_ast_tys: HashMap::new(),
            param_names: HashSet::new(),
            used_names: HashSet::new(),
            renames: HashMap::new(),
            rename_counter: 0,
            continuing_stack: Vec::new(),
        })
    }

    fn write_module(&mut self) -> Result<(), WgslError> {
        self.out.push_str("#include <metal_stdlib>\nusing namespace metal;\n\n");
        if module_calls_builtin(&self.module.ast, "sign") {
            self.out.push_str(MSL_SIGN_HELPERS);
        }

        // Top-level constants
        for c in &self.module.ast.consts {
            let ty_str = c
                .ty
                .as_ref()
                .map(|t| self.msl_type_expr(t))
                .unwrap_or_else(|| "auto".to_owned());
            let expr = self.emit_expr(&c.init);
            writeln!(self.out, "constant {ty_str} {} = {expr};", c.name).ok();
        }
        // Top-level overrides specialized to constants
        for o in &self.module.ast.overrides {
            let ty_str = o
                .ty
                .as_ref()
                .map(|t| self.msl_type_expr(t))
                .or_else(|| self.module.overrides.get(&o.name).map(|(t, _)| msl_type_from_resolved(t)))
                .unwrap_or_else(|| "float".to_owned());
            let val = if let Some(&v) = self.opts.overrides.get(&o.name) {
                match ty_str.as_str() {
                    "bool" => if v != 0.0 { "true".to_owned() } else { "false".to_owned() },
                    "uint" => format!("{}u", v as u32),
                    "int" => format!("{}", v as i32),
                    "half" => format_msl_float(v, Some('h')),
                    _ => format_msl_float(v, None),
                }
            } else if let Some(init) = &o.init {
                self.emit_expr(init)
            } else {
                "0".to_owned()
            };
            writeln!(self.out, "constant {ty_str} {} = {val};", o.name).ok();
        }
        if !self.module.ast.consts.is_empty() || !self.module.ast.overrides.is_empty() {
            self.out.push('\n');
        }

        self.write_msl_uniform_array_helpers();
        // Struct declarations (P1.7: exact WGSL byte offsets via packed_vec3 + explicit padding)
        for s in &self.module.ast.structs {
            self.write_msl_struct(s);
        }

        // Functions (helpers first in callee-before-caller order, then entry points)
        let module = self.module;
        for f in topo_sorted_helpers(&module.ast.functions) {
            if self.helper_names.contains(&f.name) {
                self.write_function(f, None)?;
            }
        }
        for f in &module.ast.functions {
            if let Some(stage) = entry_stage(&f.attrs) {
                if self.opts.entry_point.as_deref().is_some_and(|n| n != f.name) {
                    continue;
                }
                self.write_function(f, Some(stage))?;
            }
        }
        Ok(())
    }

    fn resolve_private_name(&mut self, pg: &PrivateGlobal) -> String {
        let base = msl_ident(&pg.name);
        let name = if self.param_names.contains(&base) || self.param_names.contains(&pg.name) {
            let renamed = self.alloc_numbered(&format!("_rune_priv_{}", pg.name));
            self.param_names.insert(renamed.clone());
            renamed
        } else {
            self.param_names.insert(base.clone());
            self.local_tys.insert(pg.name.clone(), pg.ty.clone());
            base
        };
        self.private_arg_names.insert(pg.name.clone(), name.clone());
        name
    }

    fn write_function(&mut self, f: &FnDecl, stage: Option<WgslStage>) -> Result<(), WgslError> {
        self.locals.clear();
        self.local_tys.clear();
        self.local_ast_tys.clear();
        self.private_arg_names.clear();
        self.param_names.clear();
        self.used_names = collect_used_names(self.module, f);
        self.renames.clear();
        self.rename_counter = 0;
        self.continuing_stack.clear();

        let stage_in = stage.and_then(|st| self.plan_stage_in(f, st));
        if let Some(plan) = &stage_in
            && !plan.fields.is_empty()
        {
            writeln!(self.out, "struct {} {{", plan.struct_name).ok();
            for (ty, name, attr) in &plan.fields {
                writeln!(self.out, "    {ty} {name}{attr};").ok();
            }
            writeln!(self.out, "}};").ok();
        }

        let ret_ty = match &f.return_ty {
            Some(rt) => self.msl_type_expr(rt),
            None => "void".to_owned(),
        };
        let stage_kw = match stage {
            Some(WgslStage::Vertex) => "vertex ",
            Some(WgslStage::Fragment) => "fragment ",
            Some(WgslStage::Compute) => "kernel ",
            None => "",
        };

        // Bare vertex @builtin(position) and fragment @builtin(frag_depth) need wrapper structs.
        let wrap_ret = match (stage, builtin_attr_name(&f.return_attrs)) {
            (Some(WgslStage::Vertex), Some("position")) => {
                let wrap = format!("_RuneVsOut_{}", f.name);
                writeln!(self.out, "struct {wrap} {{ {ret_ty} _pos [[position]]; }};").ok();
                Some(wrap)
            }
            (Some(WgslStage::Fragment), Some("frag_depth")) => {
                let wrap = format!("_RuneFsOut_{}", f.name);
                writeln!(self.out, "struct {wrap} {{ {ret_ty} _depth [[depth(any)]]; }};").ok();
                Some(wrap)
            }
            _ => None,
        };
        let actual_ret = wrap_ret.as_deref().unwrap_or(&ret_ty);

        write!(self.out, "{stage_kw}{actual_ret} {}(", msl_fn_name(&f.name, stage.is_some())).ok();
        let mut first = true;
        if let Some(plan) = &stage_in {
            if !plan.fields.is_empty() {
                write!(self.out, "{} {} [[stage_in]]", plan.struct_name, plan.param_name).ok();
                first = false;
            }
            for ep in &plan.extra_params {
                if !first {
                    self.out.push_str(", ");
                }
                first = false;
                self.out.push_str(ep);
            }
        } else {
            for p in &f.params {
                if !first {
                    self.out.push_str(", ");
                }
                first = false;
                self.locals.insert(p.name.clone(), None);
                let pname = msl_ident(&p.name);
                self.param_names.insert(pname.clone());
                self.local_ast_tys.insert(p.name.clone(), p.ty.clone());
                if let Some(pt) = self.resolve_type_expr(&p.ty) {
                    self.local_tys.insert(p.name.clone(), pt);
                }
                let ty = self.msl_type_expr(&p.ty);
                let attr = if stage.is_some() {
                    msl_param_attr(&p.attrs, &p.ty, self.module)
                } else {
                    String::new()
                };
                write!(self.out, "{ty} {pname}{attr}").ok();
            }
        }
        // Pass bound globals to both entry points (with [[buffer/texture/sampler]]) and helpers.
        for g in &self.globals {
            if !first {
                self.out.push_str(", ");
            }
            first = false;
            self.param_names.insert(g.name.clone());
            let decl =
                msl_global_param(g, stage.is_some(), &self.shared_uniform_structs, self.module);
            self.out.push_str(&decl);
        }
        if stage.is_none() {
            let privs = self.private_globals.clone();
            for pg in &privs {
                if !first {
                    self.out.push_str(", ");
                }
                first = false;
                let pname = self.resolve_private_name(pg);
                write!(self.out, "thread {}& {pname}", msl_type_from_resolved(&pg.ty)).ok();
            }
        }
        self.out.push_str(") {\n");
        if stage == Some(WgslStage::Compute) {
            for (name, ty) in &self.workgroup_globals {
                self.param_names.insert(name.clone());
                writeln!(self.out, "    threadgroup {} {name};", msl_type_from_resolved(ty)).ok();
            }
        }
        if stage.is_some() {
            let privs = self.private_globals.clone();
            for pg in &privs {
                let var_name = self.resolve_private_name(pg);
                let init_str =
                    pg.init.as_ref().map(|e| self.emit_expr(e)).unwrap_or_else(|| "{}".to_owned());
                writeln!(
                    self.out,
                    "    {} {var_name} = {init_str};",
                    msl_type_from_resolved(&pg.ty)
                )
                .ok();
            }
            if let Some(plan) = &stage_in {
                for line in &plan.unpacks {
                    writeln!(self.out, "    {line}").ok();
                }
            }
        }
        for stmt in &f.body {
            self.write_stmt(stmt, 1, wrap_ret.as_deref());
        }
        self.out.push_str("}\n\n");
        Ok(())
    }

    fn bind_local(&mut self, name: &str, init_uniform: Option<Type>) -> String {
        let base = msl_ident(name);
        let needs_rename = self.param_names.contains(name)
            || self.param_names.contains(&base)
            || self.renames.contains_key(name);
        self.locals.insert(name.to_owned(), init_uniform);
        if needs_rename {
            let renamed = loop {
                let id = self.rename_counter;
                self.rename_counter += 1;
                let candidate = format!("_rune_loc_{name}_{id}");
                if !self.param_names.contains(&candidate)
                    && self.used_names.insert(candidate.clone())
                {
                    break candidate;
                }
            };
            self.renames.insert(name.to_owned(), renamed.clone());
            renamed
        } else {
            self.used_names.insert(base.clone());
            base
        }
    }

    fn record_local_ty(&mut self, name: &str, ty: Option<Type>) {
        if let Some(t) = ty {
            self.local_tys.insert(name.to_owned(), t);
        } else {
            self.local_tys.remove(name);
        }
    }

    fn write_scoped_stmts(&mut self, stmts: &[Stmt], indent: usize, wrap_ret: Option<&str>) {
        let saved_locals = self.locals.clone();
        let saved_local_tys = self.local_tys.clone();
        let saved_renames = self.renames.clone();
        for s in stmts {
            self.write_stmt(s, indent, wrap_ret);
        }
        self.locals = saved_locals;
        self.local_tys = saved_local_tys;
        self.renames = saved_renames;
    }

    fn write_stmt(&mut self, stmt: &Stmt, indent: usize, wrap_ret: Option<&str>) {
        let pad = "    ".repeat(indent);
        match stmt {
            Stmt::Block(stmts) => {
                writeln!(self.out, "{pad}{{").ok();
                self.write_scoped_stmts(stmts, indent + 1, wrap_ret);
                writeln!(self.out, "{pad}}}").ok();
            }
            Stmt::Let { name, ty, init, .. } | Stmt::Const { name, ty, init, .. } => {
                let init_u = self.resolve_msl_uniform_type(init);
                let resolved_ty = ty
                    .as_ref()
                    .and_then(|t| self.resolve_type_expr(t))
                    .or_else(|| self.resolve_expr_type(init));
                let ty_str = self.msl_local_type_for_init(ty.as_ref(), init_u.as_ref());
                let rhs = self.emit_expr(init);
                let msl_name = self.bind_local(name, init_u);
                self.record_local_ty(name, resolved_ty);
                writeln!(self.out, "{pad}const {ty_str} {msl_name} = {rhs};").ok();
            }
            Stmt::Var { name, ty, init, .. } => {
                let init_u = init.as_ref().and_then(|e| self.resolve_msl_uniform_type(e));
                let resolved_ty = ty
                    .as_ref()
                    .and_then(|t| self.resolve_type_expr(t))
                    .or_else(|| init.as_ref().and_then(|e| self.resolve_expr_type(e)));
                let ty_str = self.msl_local_type_for_init(ty.as_ref(), init_u.as_ref());
                let rhs = init.as_ref().map(|e| self.emit_expr(e));
                let msl_name = self.bind_local(name, if rhs.is_some() { init_u } else { None });
                self.record_local_ty(name, resolved_ty);
                if let Some(rhs) = rhs {
                    writeln!(self.out, "{pad}{ty_str} {msl_name} = {rhs};").ok();
                } else {
                    writeln!(self.out, "{pad}{ty_str} {msl_name} = {{}};").ok();
                }
            }
            Stmt::Assign { lhs, op, rhs, .. } => {
                if *op == AssignOp::Mul
                    && matches!(self.resolve_expr_type(rhs), Some(Type::Mat(..)))
                {
                    let r = self.emit_expr(rhs);
                    if let Expr::Index { base, index } = lhs
                        && expr_contains_call(index)
                    {
                        let base_s = self.emit_expr(base);
                        let idx_s = self.emit_expr(index);
                        let tmp = self.alloc_unique("_rune_idx");
                        writeln!(self.out, "{pad}const auto {tmp} = {idx_s};").ok();
                        writeln!(self.out, "{pad}{base_s}[{tmp}] = ({base_s}[{tmp}] * {r});").ok();
                    } else {
                        let l = self.emit_expr(lhs);
                        writeln!(self.out, "{pad}{l} = ({l} * {r});").ok();
                    }
                } else {
                    let l = self.emit_expr(lhs);
                    let r = self.emit_expr(rhs);
                    writeln!(self.out, "{pad}{l} {} {r};", assign_op_str(*op)).ok();
                }
            }
            Stmt::PhonyAssign { rhs, .. } => {
                let r = self.emit_expr(rhs);
                writeln!(self.out, "{pad}(void)({r});").ok();
            }
            Stmt::IncrDecr { lhs, incr, .. } => {
                let l = self.emit_expr(lhs);
                writeln!(self.out, "{pad}{l}{};", if *incr { "++" } else { "--" }).ok();
            }
            Stmt::Return { value, .. } => match (value, wrap_ret) {
                (Some(v), Some(wrap)) => {
                    let e = self.emit_expr(v);
                    writeln!(self.out, "{pad}return {wrap} {{ {e} }};").ok();
                }
                (Some(v), None) => {
                    let e = self.emit_expr(v);
                    writeln!(self.out, "{pad}return {e};").ok();
                }
                (None, _) => {
                    writeln!(self.out, "{pad}return;").ok();
                }
            },
            Stmt::If { cond, then_body, else_body, .. } => {
                let c = self.emit_expr(cond);
                writeln!(self.out, "{pad}if ({c}) {{").ok();
                self.write_scoped_stmts(then_body, indent + 1, wrap_ret);
                if let Some(eb) = else_body {
                    writeln!(self.out, "{pad}}} else {{").ok();
                    self.write_scoped_stmts(eb, indent + 1, wrap_ret);
                }
                writeln!(self.out, "{pad}}}").ok();
            }
            Stmt::For { init, cond, update, body, .. } => {
                let saved_locals = self.locals.clone();
                let saved_local_tys = self.local_tys.clone();
                let saved_renames = self.renames.clone();
                let init_s = init.as_deref().map(|s| self.inline_simple_stmt(s)).unwrap_or_default();
                let cond_s = cond.as_ref().map(|e| self.emit_expr(e)).unwrap_or_default();
                let upd_s = update.as_deref().map(|s| self.inline_simple_stmt(s)).unwrap_or_default();
                writeln!(self.out, "{pad}for ({init_s}; {cond_s}; {upd_s}) {{").ok();
                self.continuing_stack.push(LoopFrame::Plain);
                self.write_scoped_stmts(body, indent + 1, wrap_ret);
                self.continuing_stack.pop();
                self.locals = saved_locals;
                self.local_tys = saved_local_tys;
                self.renames = saved_renames;
                writeln!(self.out, "{pad}}}").ok();
            }
            Stmt::While { cond, body, .. } => {
                let c = self.emit_expr(cond);
                writeln!(self.out, "{pad}while ({c}) {{").ok();
                self.continuing_stack.push(LoopFrame::Plain);
                self.write_scoped_stmts(body, indent + 1, wrap_ret);
                self.continuing_stack.pop();
                writeln!(self.out, "{pad}}}").ok();
            }
            Stmt::Loop { body, continuing, .. } => {
                writeln!(self.out, "{pad}while (true) {{").ok();
                if let Some(cont) = continuing {
                    writeln!(self.out, "{pad}    bool _rune_cont = false;").ok();
                    writeln!(self.out, "{pad}    do {{").ok();
                    self.continuing_stack.push(LoopFrame::Continuing);
                    self.write_scoped_stmts(body, indent + 2, wrap_ret);
                    self.continuing_stack.pop();
                    writeln!(self.out, "{pad}        _rune_cont = true;").ok();
                    writeln!(self.out, "{pad}    }} while (false);").ok();
                    writeln!(self.out, "{pad}    if (!_rune_cont) {{ break; }}").ok();
                    self.continuing_stack.push(LoopFrame::Plain);
                    self.write_scoped_stmts(cont, indent + 1, wrap_ret);
                    self.continuing_stack.pop();
                } else {
                    self.continuing_stack.push(LoopFrame::Plain);
                    self.write_scoped_stmts(body, indent + 1, wrap_ret);
                    self.continuing_stack.pop();
                }
                writeln!(self.out, "{pad}}}").ok();
            }
            Stmt::Switch { selector, cases, .. } => {
                let in_cont = matches!(
                    self.continuing_stack.last(),
                    Some(LoopFrame::Continuing | LoopFrame::SwitchInContinuing)
                );
                if in_cont {
                    self.continuing_stack.push(LoopFrame::SwitchInContinuing);
                }
                let sel = self.emit_expr(selector);
                writeln!(self.out, "{pad}switch ({sel}) {{").ok();
                for case in cases {
                    for s in &case.selectors {
                        let sv = self.emit_expr(s);
                        writeln!(self.out, "{pad}    case {sv}:").ok();
                    }
                    if case.is_default {
                        writeln!(self.out, "{pad}    default:").ok();
                    }
                    writeln!(self.out, "{pad}    {{").ok();
                    self.write_scoped_stmts(&case.body, indent + 2, wrap_ret);
                    writeln!(self.out, "{pad}        break;\n{pad}    }}").ok();
                }
                writeln!(self.out, "{pad}}}").ok();
                if in_cont {
                    self.continuing_stack.pop();
                    writeln!(self.out, "{pad}if (_rune_cont) {{ break; }}").ok();
                }
            }
            Stmt::Break(_) => { writeln!(self.out, "{pad}break;").ok(); }
            Stmt::Continue(_) => {
                if matches!(
                    self.continuing_stack.last(),
                    Some(LoopFrame::Continuing | LoopFrame::SwitchInContinuing)
                ) {
                    writeln!(self.out, "{pad}_rune_cont = true; break;").ok();
                } else {
                    writeln!(self.out, "{pad}continue;").ok();
                }
            }
            Stmt::Discard(_) => { writeln!(self.out, "{pad}discard_fragment();").ok(); }
            Stmt::Expr(e) => {
                let s = self.emit_expr(e);
                writeln!(self.out, "{pad}{s};").ok();
            }
        }
    }

    fn inline_simple_stmt(&mut self, stmt: &Stmt) -> String {
        match stmt {
            Stmt::Var { name, ty, init, .. } => {
                let init_u = init.as_ref().and_then(|e| self.resolve_msl_uniform_type(e));
                let resolved_ty = ty
                    .as_ref()
                    .and_then(|t| self.resolve_type_expr(t))
                    .or_else(|| init.as_ref().and_then(|e| self.resolve_expr_type(e)));
                let ty_str = self.msl_local_type_for_init(ty.as_ref(), init_u.as_ref());
                let rhs = init.as_ref().map(|e| self.emit_expr(e));
                let msl_name = self.bind_local(name, if rhs.is_some() { init_u } else { None });
                self.record_local_ty(name, resolved_ty);
                if let Some(rhs) = rhs {
                    format!("{ty_str} {msl_name} = {rhs}")
                } else {
                    format!("{ty_str} {msl_name} = {{}}")
                }
            }
            Stmt::Assign { lhs, op, rhs, .. } => {
                let l = self.emit_expr(lhs);
                let r = self.emit_expr(rhs);
                if *op == AssignOp::Mul
                    && matches!(self.resolve_expr_type(rhs), Some(Type::Mat(..)))
                {
                    format!("{l} = ({l} * {r})")
                } else {
                    format!("{l} {} {r}", assign_op_str(*op))
                }
            }
            Stmt::IncrDecr { lhs, incr, .. } => {
                format!("{}{}", self.emit_expr(lhs), if *incr { "++" } else { "--" })
            }
            Stmt::Expr(e) => self.emit_expr(e),
            _ => String::new(),
        }
    }

    pub(super) fn emit_expr(&self, expr: &Expr) -> String {
        match expr {
            Expr::Lit(Literal::Bool(b)) => if *b { "true" } else { "false" }.to_owned(),
            Expr::Lit(Literal::Int(v, Some('u'))) => format!("{}u", *v as u32),
            Expr::Lit(Literal::Int(v, _)) => format!("{v}"),
            Expr::Lit(Literal::Float(v, sfx)) => format_msl_float(*v, *sfx),
            Expr::Ident(name) => self.renames.get(name).cloned().unwrap_or_else(|| msl_ident(name)),
            Expr::Unary { op, expr } => {
                if *op == UnOp::Neg
                    && let Some(Type::Mat(_, _, s)) = self.resolve_expr_type(expr)
                {
                    let one = if s == Scalar::F16 { "-1.0h" } else { "-1.0f" };
                    return format!("({} * {one})", self.emit_expr(expr));
                }
                let op_s = match op {
                    UnOp::Neg => "-",
                    UnOp::Not => "!",
                    UnOp::BitNot => "~",
                    UnOp::AddrOf => "&",
                    UnOp::Deref => "*",
                };
                format!("({op_s}{})", self.emit_expr(expr))
            }
            Expr::Binary { op, left, right } => {
                format!("({} {} {})", self.emit_expr(left), bin_op_str(*op), self.emit_expr(right))
            }
            Expr::Member { base, field } => format!("{}.{}", self.emit_expr(base), msl_ident(field)),
            Expr::Index { base, index } => {
                let suffix = if self.is_wrapped_msl_uniform_array(base) { ".v" } else { "" };
                format!("{}[{}]{suffix}", self.emit_expr(base), self.emit_expr(index))
            }
            Expr::Call { callee, template_args, args } => {
                self.emit_call(callee, template_args, args)
            }
        }
    }

    fn emit_call(&self, callee: &str, template_args: &[TemplateArg], args: &[Expr]) -> String {
        let a: Vec<String> = args.iter().map(|e| self.emit_expr(e)).collect();
        if let Some(tex) = self.emit_msl_texture_call(callee, args, &a) {
            return tex;
        }
        match callee {
            "bitcast" if a.len() == 1 => {
                let target = match template_args.first() {
                    Some(TemplateArg::Type(t)) => self.msl_type_expr(t),
                    _ => "float".to_owned(),
                };
                format!("as_type<{target}>({})", a[0])
            }
            "array" => {
                let elem_ty = match template_args.first() {
                    Some(TemplateArg::Type(t)) => self.msl_type_expr(t),
                    _ => infer_msl_elem_type(args.first()),
                };
                format!("metal::array<{elem_ty}, {}>{{{}}}", a.len(), a.join(", "))
            }
            "dpdx" if a.len() == 1 => format!("dfdx({})", a[0]),
            "dpdy" if a.len() == 1 => format!("dfdy({})", a[0]),
            "inverseSqrt" if a.len() == 1 => format!("rsqrt({})", a[0]),
            "sign" if a.len() == 1 => format!("_rune_sign({})", a[0]),
            "workgroupBarrier" => "threadgroup_barrier(mem_flags::mem_threadgroup)".to_owned(),
            "storageBarrier" => "threadgroup_barrier(mem_flags::mem_device)".to_owned(),
            "atomicLoad" if a.len() == 1 => format!("atomic_load_explicit({}, memory_order_relaxed)", a[0]),
            "atomicStore" if a.len() == 2 => format!("atomic_store_explicit({}, {}, memory_order_relaxed)", a[0], a[1]),
            "atomicAdd" if a.len() == 2 => format!("atomic_fetch_add_explicit({}, {}, memory_order_relaxed)", a[0], a[1]),
            "atomicSub" if a.len() == 2 => format!("atomic_fetch_sub_explicit({}, {}, memory_order_relaxed)", a[0], a[1]),
            "atomicMax" if a.len() == 2 => format!("atomic_fetch_max_explicit({}, {}, memory_order_relaxed)", a[0], a[1]),
            "atomicMin" if a.len() == 2 => format!("atomic_fetch_min_explicit({}, {}, memory_order_relaxed)", a[0], a[1]),
            "atomicAnd" if a.len() == 2 => format!("atomic_fetch_and_explicit({}, {}, memory_order_relaxed)", a[0], a[1]),
            "atomicOr" if a.len() == 2 => format!("atomic_fetch_or_explicit({}, {}, memory_order_relaxed)", a[0], a[1]),
            "atomicXor" if a.len() == 2 => format!("atomic_fetch_xor_explicit({}, {}, memory_order_relaxed)", a[0], a[1]),
            "atomicExchange" if a.len() == 2 => format!("atomic_exchange_explicit({}, {}, memory_order_relaxed)", a[0], a[1]),
            "select" if a.len() == 3 => format!("metal::select({}, {}, {})", a[0], a[1], a[2]),
            _ => {
                // Struct constructor
                if self.struct_names.contains(callee) {
                    return format!("{callee}{{{}}}", a.join(", "));
                }
                // Vector/matrix/scalar type constructor (including aliases)
                if let Some(msl_ty) = self.msl_ctor_name(callee, template_args) {
                    if self.struct_names.contains(&msl_ty) {
                        return format!("{msl_ty}{{{}}}", a.join(", "));
                    }
                    return format!("{msl_ty}({})", a.join(", "));
                }
                // Helper function call: append bound globals followed by private globals
                if self.helper_names.contains(callee)
                    && (!self.globals.is_empty() || !self.private_globals.is_empty())
                {
                    let mut full = a;
                    for g in &self.globals {
                        full.push(g.name.clone());
                    }
                    for pg in &self.private_globals {
                        let arg = self
                            .private_arg_names
                            .get(&pg.name)
                            .cloned()
                            .unwrap_or_else(|| msl_ident(&pg.name));
                        full.push(arg);
                    }
                    return format!("{callee}({})", full.join(", "));
                }
                format!("{callee}({})", a.join(", "))
            }
        }
    }

}
