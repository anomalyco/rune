//! Zero-dependency WGSL -> MSL 2.3–3.1 translator matching `crates/rune-gpu/src/metal/layout.rs`.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use super::ast::*;
use super::check::{Scalar, Type, ValidatedModule};
#[cfg(test)]
mod batch1_tests;
#[cfg(test)]
mod binding_tests;
mod bindings;
mod ext_sizes;
#[cfg(test)]
mod ext_sizes_tests;
mod helpers;
mod stage_in;
mod texture;
use bindings::{PrivateGlobal, ResolvedGlobals, collect_used_names, resolve_globals};
use ext_sizes::{
    MslHelperNames, RtaAlias, existing_local_idx_param, msl_workgroup_type_size, scalar_of_type,
    write_sizes_struct,
};
use helpers::*;
use stage_in::{IoStructRoles, RetWrap, collect_io_struct_roles, expr_contains_call};
use texture::{
    alloc_ext_tex_globals, format_ext_tex_params, is_ext_tex_type, write_ext_tex_helpers,
    write_ext_tex_types, write_sample2d_clamp_helper,
};
use super::{WgslError, WgslStage};

/// Metal slot assignment for one `@group/@binding` resource.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MslBindTarget {
    pub buffer: Option<u8>,
    pub texture: Option<u8>,
    pub sampler: Option<u8>,
    /// Optional `([plane0, plane1, plane2], params_buffer)` slots for `texture_external`.
    pub external_texture: Option<([u8; 3], u8)>,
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
    /// Optional buffer slot for `_mslBufferSizes` (defaults to next free buffer slot when needed).
    pub sizes_buffer: Option<u8>,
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
    /// Reachable runtime-sized storage bindings (`(group, binding)`) matching `_mslBufferSizes`.
    pub sized_bindings: Vec<(u32, u32)>,
    /// Raw byte lengths of reachable `var<workgroup>` globals for compute entry points.
    pub workgroup_memory: Vec<u32>,
}

pub fn emit_msl(module: &ValidatedModule, opts: &MslOptions) -> Result<MslOutput, WgslError> {
    let mut w = MslWriter::new(module, opts)?;
    w.write_module()?;
    let eps: Vec<_> = module
        .entry_points()
        .iter()
        .filter(|e| opts.entry_point.as_deref().is_none_or(|n| n == e.name))
        .map(|e| (msl_fn_name(&e.name, true), e.stage, e.workgroup_size))
        .collect();
    let workgroup_memory = if eps.iter().any(|(_, st, _)| *st == WgslStage::Compute) {
        w.workgroup_globals.iter().map(|(_, ty)| msl_workgroup_type_size(ty, module)).collect()
    } else {
        Vec::new()
    };
    Ok(MslOutput {
        source: w.out,
        entry_points: eps,
        sized_bindings: w.sized_bindings,
        workgroup_memory,
    })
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
    pub(super) workgroup_globals: Vec<(String, Type)>,
    pub(super) wg_ptr_names: Vec<String>,
    pub(super) private_globals: Vec<PrivateGlobal>,
    pub(super) private_arg_names: HashMap<String, String>,
    pub(super) helper_names: HashSet<String>,
    pub(super) struct_names: HashSet<String>,
    pub(super) io_structs: HashMap<String, WgslStage>,
    pub(super) vs_out_structs: HashSet<String>,
    pub(super) frag_out_structs: HashSet<String>,
    pub(super) conflicting_io_structs: HashSet<String>,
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
    pub(super) renames: HashMap<String, String>,
    rename_counter: usize,
    /// Stack tracking loop/switch nesting for WGSL `continuing` block propagation on `continue`.
    continuing_stack: Vec<LoopFrame>,
    need_mat_mul_assign: bool,
    pub(super) need_tex_dims_helper: Cell<bool>,
    pub(super) need_ext_tex_helpers: Cell<bool>,
    pub(super) need_sample2d_clamp: Cell<bool>,
    pub(super) has_ext_tex_param: bool,
    pub(super) names: MslHelperNames,
    pub(super) ext_global_names: HashMap<String, [String; 4]>,
    pub(super) ext_param_names: HashMap<String, [String; 4]>,
    sized_bindings: Vec<(u32, u32)>,
    pub(super) sized_indices: HashMap<String, usize>,
    pub(super) sizes_buffer: Option<u8>,
    pub(super) array_len_fns: HashSet<String>,
    pub(super) rta_aliases: HashMap<String, RtaAlias>,
    current_ret_scalar: Option<Scalar>,
}

impl<'a> MslWriter<'a> {
    fn new(module: &'a ValidatedModule, opts: &'a MslOptions) -> Result<Self, WgslError> {
        let ResolvedGlobals {
            globals,
            workgroup_globals,
            private_globals,
            reachable_fns,
            sized_bindings,
            sized_indices,
            sizes_buffer,
            array_len_fns,
        } = resolve_globals(module, opts)?;

        let struct_names = module.structs().keys().cloned().collect();
        let IoStructRoles {
            io_structs, vs_out_structs, frag_out_structs, conflicting_io_structs, helper_names,
        } = collect_io_struct_roles(module, reachable_fns.as_ref());
        let mut names = MslHelperNames::allocate(module);
        let wg_ptr_names = workgroup_globals.iter().map(|(n, _)| names.alloc(&format!("_tg_{n}"))).collect();
        let ext_global_names = alloc_ext_tex_globals(&globals, &mut names);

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
            wg_ptr_names,
            private_globals,
            private_arg_names: HashMap::new(),
            helper_names,
            struct_names,
            io_structs,
            vs_out_structs,
            frag_out_structs,
            conflicting_io_structs,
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
            need_mat_mul_assign: false,
            need_tex_dims_helper: Cell::new(false),
            need_ext_tex_helpers: Cell::new(false),
            need_sample2d_clamp: Cell::new(false),
            has_ext_tex_param: false,
            names,
            ext_global_names,
            ext_param_names: HashMap::new(),
            sized_bindings,
            sized_indices,
            sizes_buffer,
            array_len_fns,
            rta_aliases: HashMap::new(),
            current_ret_scalar: None,
        })
    }

    fn write_module(&mut self) -> Result<(), WgslError> {
        self.out.push_str("#include <metal_stdlib>\nusing namespace metal;\n\n");
        if module_calls_builtin(&self.module.ast, "sign") {
            self.out.push_str(MSL_SIGN_HELPERS);
        }
        let helper_insert = self.out.len();

        // Top-level constants
        for c in &self.module.ast.consts {
            let declared = c.ty.as_ref().and_then(|t| self.resolve_type_expr(t));
            let ty_str = c.ty.as_ref().map(|t| self.msl_type_expr(t)).unwrap_or_else(|| "auto".to_owned());
            let expr = self.emit_expr_with_expected(&c.init, declared.as_ref().and_then(scalar_of_type));
            writeln!(self.out, "constant {ty_str} {} = {expr};", c.name).ok();
        }
        // Top-level overrides specialized to constants
        for o in &self.module.ast.overrides {
            let resolved_o = o
                .ty
                .as_ref()
                .and_then(|t| self.resolve_type_expr(t))
                .or_else(|| self.module.overrides.get(&o.name).map(|(t, _)| t.clone()));
            let ty_str = o
                .ty
                .as_ref()
                .map(|t| self.msl_type_expr(t))
                .or_else(|| resolved_o.as_ref().map(msl_type_from_resolved))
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
                self.emit_expr_with_expected(init, resolved_o.as_ref().and_then(scalar_of_type))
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
        let mut preamble = String::new();
        if !self.sized_bindings.is_empty() {
            write_sizes_struct(&mut preamble, &self.names.sizes_struct, self.sized_bindings.len());
        }
        let has_ext_tex = !self.ext_global_names.is_empty() || self.has_ext_tex_param;
        if has_ext_tex || self.need_ext_tex_helpers.get() {
            write_ext_tex_types(&mut preamble, &self.names);
        }
        if self.need_ext_tex_helpers.get() {
            write_ext_tex_helpers(&mut preamble, &self.names);
        }
        if self.need_sample2d_clamp.get() {
            write_sample2d_clamp_helper(&mut preamble, &self.names.sample2d_clamp);
        }
        if self.need_mat_mul_assign {
            write_msl_mat_mul_assign_helpers(&mut preamble, &self.names.mat_mul_assign);
        }
        if self.need_tex_dims_helper.get() {
            write_msl_tex_dims_helpers(&mut preamble, &self.names.tex_dims2, &self.names.tex_dims3);
        }
        if !preamble.is_empty() {
            self.out.insert_str(helper_insert, &preamble);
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
        self.ext_param_names.clear();
        self.rta_aliases.clear();
        self.param_names.clear();
        self.used_names = collect_used_names(self.module, f);
        self.renames.clear();
        self.rename_counter = 0;
        self.continuing_stack.clear();
        self.current_ret_scalar =
            f.return_ty.as_ref().and_then(|t| self.resolve_type_expr(t)).as_ref().and_then(scalar_of_type);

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

        let wrap_ret = self.plan_ret_wrap(f, stage, &ret_ty);
        let actual_ret = wrap_ret.as_ref().map_or(ret_ty.as_str(), RetWrap::msl_type);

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
                if stage.is_none() && is_ext_tex_type(self.module, &p.ty) {
                    self.write_ext_tex_helper_param(&p.name);
                    continue;
                }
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
            let decl = if g.ty == Type::TextureExternal {
                let parts = &self.ext_global_names[&g.name];
                for part in parts {
                    self.param_names.insert(part.clone());
                    self.used_names.insert(part.clone());
                }
                let slots = stage.is_some().then(|| g.slot.external_texture.unwrap_or(([0, 1, 2], 0)));
                format_ext_tex_params(parts, slots, &self.names.ext_params)
            } else {
                msl_global_param(g, stage.is_some(), &self.shared_uniform_structs, self.module)
            };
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
        if let Some(slot) = self.sizes_buffer
            && (stage.is_some() || self.array_len_fns.contains(&f.name))
        {
            if !first {
                self.out.push_str(", ");
            }
            first = false;
            let (sty, sparam) = (&self.names.sizes_struct, &self.names.sizes_param);
            self.param_names.insert(sparam.clone());
            if stage.is_some() {
                write!(self.out, "constant {sty}& {sparam} [[buffer({slot})]]").ok();
            } else {
                write!(self.out, "constant {sty}& {sparam}").ok();
            }
        }
        let wg_li = if stage == Some(WgslStage::Compute) && !self.workgroup_globals.is_empty() {
            self.write_workgroup_params(&mut first);
            Some(existing_local_idx_param(f, stage_in.as_ref()).unwrap_or_else(|| {
                let n = self.alloc_unique("_rune_local_idx");
                self.param_names.insert(n.clone());
                if !first {
                    self.out.push_str(", ");
                }
                write!(self.out, "uint {n} [[thread_index_in_threadgroup]]").ok();
                n
            }))
        } else {
            None
        };
        self.out.push_str(") {\n");
        if stage == Some(WgslStage::Compute) {
            self.write_workgroup_prologue(wg_li.as_deref());
        }
        if stage.is_some() {
            let privs = self.private_globals.clone();
            for pg in &privs {
                let var_name = self.resolve_private_name(pg);
                let init_str = pg
                    .init
                    .as_ref()
                    .map(|e| self.emit_expr_with_expected(e, scalar_of_type(&pg.ty)))
                    .unwrap_or_else(|| "{}".to_owned());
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
            self.write_stmt(stmt, 1, wrap_ret.as_ref());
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

    fn write_scoped_stmts(&mut self, stmts: &[Stmt], indent: usize, wrap_ret: Option<&RetWrap>) {
        let (saved_locals, saved_local_tys, saved_renames, saved_rta) =
            (self.locals.clone(), self.local_tys.clone(), self.renames.clone(), self.rta_aliases.clone());
        for s in stmts {
            self.write_stmt(s, indent, wrap_ret);
        }
        (self.locals, self.local_tys, self.renames, self.rta_aliases) =
            (saved_locals, saved_local_tys, saved_renames, saved_rta);
    }

    fn write_stmt(&mut self, stmt: &Stmt, indent: usize, wrap_ret: Option<&RetWrap>) {
        let pad = "    ".repeat(indent);
        match stmt {
            Stmt::Block(stmts) => {
                writeln!(self.out, "{pad}{{").ok();
                self.write_scoped_stmts(stmts, indent + 1, wrap_ret);
                writeln!(self.out, "{pad}}}").ok();
            }
            Stmt::Let { name, ty, init, .. } | Stmt::Const { name, ty, init, .. } => {
                let rta = matches!(stmt, Stmt::Let { .. }).then(|| self.resolve_rta_ptr(init)).flatten();
                let init_u = self.resolve_msl_uniform_type(init);
                let declared = ty.as_ref().and_then(|t| self.resolve_type_expr(t));
                let exp = declared.as_ref().and_then(scalar_of_type);
                let resolved_ty = declared.or_else(|| self.resolve_msl_expr_type(init, exp));
                let ty_str = self.msl_local_type_for_init(ty.as_ref(), init_u.as_ref());
                let rhs = self.emit_expr_with_expected(init, exp);
                let msl_name = self.bind_local(name, init_u);
                self.record_local_ty(name, resolved_ty);
                self.record_rta_alias(name, rta);
                writeln!(self.out, "{pad}const {ty_str} {msl_name} = {rhs};").ok();
            }
            Stmt::Var { name, ty, init, .. } => {
                let init_u = init.as_ref().and_then(|e| self.resolve_msl_uniform_type(e));
                let declared = ty.as_ref().and_then(|t| self.resolve_type_expr(t));
                let exp = declared.as_ref().and_then(scalar_of_type);
                let resolved_ty = declared.or_else(|| init.as_ref().and_then(|e| self.resolve_msl_expr_type(e, exp)));
                let ty_str = self.msl_local_type_for_init(ty.as_ref(), init_u.as_ref());
                let rhs = init.as_ref().map(|e| self.emit_expr_with_expected(e, exp));
                let msl_name = self.bind_local(name, if rhs.is_some() { init_u } else { None });
                self.record_local_ty(name, resolved_ty);
                self.rta_aliases.remove(name);
                if let Some(rhs) = rhs {
                    writeln!(self.out, "{pad}{ty_str} {msl_name} = {rhs};").ok();
                } else {
                    writeln!(self.out, "{pad}{ty_str} {msl_name} = {{}};").ok();
                }
            }
            Stmt::Assign { lhs, op, rhs, .. } => {
                let s = self.emit_assign_expr(lhs, *op, rhs);
                writeln!(self.out, "{pad}{s};").ok();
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
                (Some(v), Some(RetWrap::Bare(wrap))) => {
                    let e = self.emit_expr_with_expected(v, self.current_ret_scalar);
                    writeln!(self.out, "{pad}return {wrap} {{ {e} }};").ok();
                }
                (Some(v), Some(RetWrap::Struct { wrap_name, src_name, fields })) => {
                    let e = self.emit_expr_with_expected(v, self.current_ret_scalar);
                    let tmp = self.alloc_unique("_rune_ret");
                    let args =
                        fields.iter().map(|fld| format!("{tmp}.{fld}")).collect::<Vec<_>>().join(", ");
                    writeln!(
                        self.out,
                        "{pad}{{ const {src_name} {tmp} = {e}; return {wrap_name}{{ {args} }}; }}"
                    )
                    .ok();
                }
                (Some(v), None) => {
                    let e = self.emit_expr_with_expected(v, self.current_ret_scalar);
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
                let (saved_locals, saved_local_tys, saved_renames, saved_rta) =
                    (self.locals.clone(), self.local_tys.clone(), self.renames.clone(), self.rta_aliases.clone());
                let init_s = init.as_deref().map(|s| self.inline_simple_stmt(s)).unwrap_or_default();
                let cond_s = cond.as_ref().map(|e| self.emit_expr(e)).unwrap_or_default();
                let upd_s = update.as_deref().map(|s| self.inline_simple_stmt(s)).unwrap_or_default();
                writeln!(self.out, "{pad}for ({init_s}; {cond_s}; {upd_s}) {{").ok();
                self.continuing_stack.push(LoopFrame::Plain);
                self.write_scoped_stmts(body, indent + 1, wrap_ret);
                self.continuing_stack.pop();
                (self.locals, self.local_tys, self.renames, self.rta_aliases) =
                    (saved_locals, saved_local_tys, saved_renames, saved_rta);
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

    fn emit_assign_expr(&mut self, lhs: &Expr, op: AssignOp, rhs: &Expr) -> String {
        let l = self.emit_expr(lhs);
        let rhs_exp = if matches!(op, AssignOp::Shl | AssignOp::Shr) {
            Some(Scalar::U32)
        } else {
            self.resolve_msl_expr_type(lhs, None).as_ref().and_then(scalar_of_type)
        };
        let r = self.emit_expr_with_expected(rhs, rhs_exp);
        if op == AssignOp::Mul && matches!(self.resolve_msl_expr_type(rhs, rhs_exp), Some(Type::Mat(..))) {
            if expr_contains_call(lhs) {
                self.need_mat_mul_assign = true;
                format!("{}({l}, {r})", self.names.mat_mul_assign)
            } else {
                format!("{l} = ({l} * {r})")
            }
        } else {
            format!("{l} {} {r}", assign_op_str(op))
        }
    }

    fn inline_simple_stmt(&mut self, stmt: &Stmt) -> String {
        match stmt {
            Stmt::Var { name, ty, init, .. } => {
                let init_u = init.as_ref().and_then(|e| self.resolve_msl_uniform_type(e));
                let declared = ty.as_ref().and_then(|t| self.resolve_type_expr(t));
                let exp = declared.as_ref().and_then(scalar_of_type);
                let resolved_ty = declared.or_else(|| init.as_ref().and_then(|e| self.resolve_msl_expr_type(e, exp)));
                let ty_str = self.msl_local_type_for_init(ty.as_ref(), init_u.as_ref());
                let rhs = init.as_ref().map(|e| self.emit_expr_with_expected(e, exp));
                let msl_name = self.bind_local(name, if rhs.is_some() { init_u } else { None });
                self.record_local_ty(name, resolved_ty);
                self.rta_aliases.remove(name);
                if let Some(rhs) = rhs {
                    format!("{ty_str} {msl_name} = {rhs}")
                } else {
                    format!("{ty_str} {msl_name} = {{}}")
                }
            }
            Stmt::Assign { lhs, op, rhs, .. } => self.emit_assign_expr(lhs, *op, rhs),
            Stmt::IncrDecr { lhs, incr, .. } => {
                format!("{}{}", self.emit_expr(lhs), if *incr { "++" } else { "--" })
            }
            Stmt::Expr(e) => self.emit_expr(e),
            _ => String::new(),
        }
    }

    pub(super) fn emit_expr(&self, expr: &Expr) -> String {
        self.emit_expr_with_expected(expr, None)
    }

}
