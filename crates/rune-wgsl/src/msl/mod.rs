//! Zero-dependency WGSL -> MSL 2.3–3.1 translator matching `crates/rune-gpu/src/metal/layout.rs`.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use super::ast::*;
use super::check::{GlobalBindingInfo, Scalar, Type, ValidatedModule};
#[cfg(test)]
mod batch1_tests;
#[cfg(test)]
mod batch2_tests;
#[cfg(test)]
mod binding_tests;
mod bindings;
mod bit_builtins;
#[cfg(test)]
mod bit_builtins_tests;
mod component_store;
#[cfg(test)]
mod component_store_tests;
mod ext_sizes;
#[cfg(test)]
mod ext_sizes_tests;
mod helper_scope;
mod helpers;
mod ptr_ident;
mod stage_in;
mod subgroup;
mod texture;
use bindings::{
    FnScope, PrivateGlobal, ResolvedGlobals, collect_fn_names, collect_top_level_names,
    has_duplicate_group_binding, resolve_globals, resolve_scoped_globals,
};
use ext_sizes::{MslHelperNames, RtaAlias, scalar_of_type};
use helper_scope::{DeclIndexes, Indent, ScopeLog, collect_helper_scopes};
use helpers::*;
use ptr_ident::{
    build_module_idents, existing_local_idx_param,
    msl_workgroup_type_size, write_msl_fmod_assign_helpers, write_msl_mat_mul_assign_helpers,
    write_msl_tex_dims_helpers, write_sizes_struct,
};
use stage_in::{
    IoStructRoles, RetWrap, collect_f16_consts, collect_io_struct_roles, collect_struct_usage,
};
use texture::{
    alloc_ext_tex_globals, is_ext_tex_type, write_ext_tex_helpers, write_ext_tex_types,
    write_sample2d_clamp_helper,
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
    if module.uses_view_index_in(opts.entry_point.as_deref()) {
        return Err(WgslError::msg("MSL: @builtin(view_index) is not supported on this backend yet"));
    }
    let mut w = MslWriter::new(module, opts)?;
    w.write_module()?;
    let eps: Vec<_> = module
        .entry_points()
        .iter()
        .filter(|e| opts.entry_point.as_deref().is_none_or(|n| n == e.name))
        .map(|e| (w.module_fn_name(&e.name), e.stage, e.workgroup_size))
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
    pub(super) wg_ptr_names: HashMap<String, String>,
    private_globals: Vec<PrivateGlobal>,
    pub(super) private_arg_names: HashMap<String, String>,
    pub(super) wg_arg_names: HashMap<String, String>,
    pub(super) global_arg_names: HashMap<String, String>,
    pub(super) ext_global_arg_names: HashMap<String, [String; 4]>,
    pub(super) emitted_locals: HashMap<String, String>,
    pub(super) f16_consts: HashSet<String>,
    pub(super) module_idents: HashMap<String, String>,
    pub(super) module_ident_owners: HashMap<String, String>,
    pub(super) emit_error: RefCell<Option<WgslError>>,
    fn_scopes: HashMap<String, FnScope>,
    pub(super) helper_names: HashSet<String>,
    pub(super) struct_names: HashSet<String>,
    pub(super) global_by_name: HashMap<&'a str, &'a GlobalBindingInfo>,
    pub(super) struct_by_name: HashMap<&'a str, &'a StructDecl>,
    pub(super) fn_by_name: HashMap<&'a str, &'a FnDecl>,
    pub(super) override_names: HashSet<&'a str>,
    pub(super) storage_array_globals: HashSet<&'a str>,
    pub(super) const_tys: HashMap<&'a str, Option<Type>>,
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
    /// Module-level and emitted `module_idents` names reused to seed `used_names` per function.
    top_used_names: HashSet<String>,
    /// All module-level and active-function identifier names (plus synthesized renames) to avoid.
    pub(super) used_names: HashSet<String>,
    /// Lexical rename map (`wgsl_name -> msl_name`) for locals that shadow `param_names`.
    pub(super) renames: HashMap<String, String>,
    pub(super) rename_counter: usize,
    /// Stack tracking loop/switch nesting for WGSL `continuing` block propagation on `continue`.
    continuing_stack: Vec<LoopFrame>,
    calls_sign: bool,
    pub(super) need_mat_mul_assign: bool,
    pub(super) need_fmod_assign: bool,
    pub(super) need_tex_dims_helper: Cell<bool>,
    pub(super) need_ext_tex_helpers: Cell<bool>,
    pub(super) need_sample2d_clamp: Cell<bool>,
    pub(super) need_bit_helpers: Cell<u8>,
    pub(super) has_ext_tex_param: bool,
    pub(super) names: MslHelperNames,
    pub(super) ext_global_names: HashMap<String, [String; 4]>,
    pub(super) ext_param_names: HashMap<String, [String; 4]>,
    sized_bindings: Vec<(u32, u32)>,
    pub(super) sized_indices: HashMap<String, usize>,
    pub(super) sizes_buffer: Option<u8>,
    pub(super) array_len_fns: HashSet<String>,
    pub(super) rta_aliases: HashMap<String, RtaAlias>,
    /// Undo log for scoped mutations to `locals`, `local_tys`, `renames`, `emitted_locals`, and `rta_aliases`.
    scope: ScopeLog,
    current_ret_scalar: Option<Scalar>,
}

impl<'a> MslWriter<'a> {
    fn new(module: &'a ValidatedModule, opts: &'a MslOptions) -> Result<Self, WgslError> {
        let (resolved, scoped) =
            if opts.entry_point.is_none() && has_duplicate_group_binding(module) {
                let (r, s) = resolve_scoped_globals(module, opts)?;
                (r, Some(s))
            } else {
                (resolve_globals(module, opts)?, None)
            };
        let struct_names = module.structs().keys().cloned().collect();
        let IoStructRoles {
            io_structs, vs_out_structs, frag_out_structs, conflicting_io_structs, helper_names,
        } = collect_io_struct_roles(module, resolved.reachable_fns.as_ref());
        let fn_scopes =
            scoped.unwrap_or_else(|| collect_helper_scopes(module, &resolved, &helper_names));
        let ResolvedGlobals {
            globals,
            workgroup_globals,
            private_globals,
            reachable_fns: _,
            sized_bindings,
            sized_indices,
            sizes_buffer,
            array_len_fns,
        } = resolved;
        let (module_idents, module_ident_owners) = build_module_idents(module);
        let mut top_used_names =
            HashSet::with_capacity(module_idents.len() + module.ast.aliases.len());
        let top_calls_sign = collect_top_level_names(module, &mut top_used_names);
        let f16_consts = collect_f16_consts(module);
        let (mut names, calls_sign) =
            MslHelperNames::allocate(module, &top_used_names, top_calls_sign);
        for emitted in module_idents.values() {
            names.reserve(emitted);
        }
        top_used_names.extend(module_idents.values().cloned());
        let wg_ptr_names = workgroup_globals
            .iter()
            .map(|(n, _)| (n.clone(), names.alloc(&format!("_tg_{n}"))))
            .collect();
        let ext_global_names = alloc_ext_tex_globals(&globals, &mut names);
        let (buffer_structs, uniform_only_structs, shared_uniform_structs) =
            collect_struct_usage(module, &io_structs);
        let DeclIndexes {
            global_by_name, struct_by_name, fn_by_name, override_names, storage_array_globals,
        } = DeclIndexes::new(module, &globals);
        let mut writer = Self {
            module,
            opts,
            out: String::with_capacity(4096),
            globals,
            workgroup_globals,
            wg_ptr_names,
            private_globals,
            private_arg_names: HashMap::new(),
            wg_arg_names: HashMap::new(),
            global_arg_names: HashMap::new(),
            ext_global_arg_names: HashMap::new(),
            emitted_locals: HashMap::new(),
            f16_consts,
            module_idents,
            module_ident_owners,
            emit_error: RefCell::new(None),
            fn_scopes,
            helper_names,
            struct_names,
            global_by_name,
            struct_by_name,
            fn_by_name,
            override_names,
            storage_array_globals,
            const_tys: HashMap::new(),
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
            top_used_names,
            used_names: HashSet::new(),
            renames: HashMap::new(),
            rename_counter: 0,
            continuing_stack: Vec::new(),
            calls_sign,
            need_mat_mul_assign: false,
            need_fmod_assign: false,
            need_tex_dims_helper: Cell::new(false),
            need_ext_tex_helpers: Cell::new(false),
            need_sample2d_clamp: Cell::new(false),
            need_bit_helpers: Cell::new(0),
            has_ext_tex_param: false,
            names,
            ext_global_names,
            ext_param_names: HashMap::new(),
            sized_bindings,
            sized_indices,
            sizes_buffer,
            array_len_fns,
            rta_aliases: HashMap::new(),
            scope: ScopeLog::default(),
            current_ret_scalar: None,
        };
        writer.precompute_const_tys();
        Ok(writer)
    }

    fn write_module(&mut self) -> Result<(), WgslError> {
        self.out.push_str("#include <metal_stdlib>\nusing namespace metal;\n\n");
        if self.calls_sign { self.out.push_str(MSL_SIGN_HELPERS); }
        if self.globals.iter().any(|g| matches!(g.ty, Type::BindingArray { .. }) && g.slot.texture.is_none()) { self.out.push_str(helpers::MSL_BINDING_ARRAY_HELPER); }
        let helper_insert = self.out.len();

        // Top-level constants
        for c in &self.module.ast.consts {
            let declared = c.ty.as_ref().and_then(|t| self.resolve_type_expr(t));
            let ty_str = c.ty.as_ref().map(|t| self.msl_type_expr(t)).unwrap_or_else(|| "auto".to_owned());
            let expr = self.emit_expr_with_expected(&c.init, declared.as_ref().and_then(scalar_of_type));
            writeln!(self.out, "constant {ty_str} {} = {expr};", self.module_ident(&c.name)).ok();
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
                .or_else(|| resolved_o.as_ref().map(|t| self.msl_type_resolved(t)))
                .unwrap_or_else(|| "float".to_owned());
            let val = if let Some(&v) = self.opts.overrides.get(&o.name) {
                match ty_str.as_str() {
                    "bool" => if v != 0.0 { "true".to_owned() } else { "false".to_owned() },
                    "uint" => format!("{}u", v as u32),
                    "int" => format_msl_i32(if v.is_nan() { 0 } else { v as i32 }),
                    "half" => format_msl_float(v, Some('h')),
                    _ => format_msl_float(v, None),
                }
            } else if let Some(init) = &o.init {
                self.emit_expr_with_expected(init, resolved_o.as_ref().and_then(scalar_of_type))
            } else {
                "0".to_owned()
            };
            writeln!(self.out, "constant {ty_str} {} = {val};", self.module_ident(&o.name)).ok();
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
        if self.need_fmod_assign {
            write_msl_fmod_assign_helpers(&mut preamble, &self.names.fmod_assign);
        }
        if self.need_tex_dims_helper.get() {
            write_msl_tex_dims_helpers(&mut preamble, &self.names.tex_dims2, &self.names.tex_dims3);
        }
        self.write_msl_bit_helpers(&mut preamble);
        if let Some(err) = self.emit_error.borrow_mut().take() {
            return Err(err);
        }
        if !preamble.is_empty() {
            self.out.insert_str(helper_insert, &preamble);
        }
        Ok(())
    }

    fn write_function(&mut self, f: &FnDecl, stage: Option<WgslStage>) -> Result<(), WgslError> {
        self.locals.clear();
        self.local_tys.clear();
        self.local_ast_tys.clear();
        self.private_arg_names.clear();
        self.wg_arg_names.clear();
        self.global_arg_names.clear();
        self.ext_global_arg_names.clear();
        self.emitted_locals.clear();
        self.ext_param_names.clear();
        self.rta_aliases.clear();
        self.param_names.clear();
        self.used_names.clone_from(&self.top_used_names);
        collect_fn_names(f, &mut self.used_names);
        self.renames.clear();
        self.scope.clear();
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

        write!(self.out, "{stage_kw}{actual_ret} {}(", self.module_fn_name(&f.name)).ok();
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
                self.local_ast_tys.insert(p.name.clone(), p.ty.clone());
                if stage.is_none() && is_ext_tex_type(self.module, &p.ty) {
                    self.param_names.insert(msl_ident(&p.name));
                    self.write_ext_tex_helper_param(&p.name);
                    continue;
                }
                let pname = self.bind_param(&p.name);
                if let Some(pt) = self.resolve_type_expr(&p.ty) {
                    if let Type::Ptr { space: AddressSpace::Uniform, inner, .. } = &pt {
                        self.locals.insert(p.name.clone(), Some((**inner).clone()));
                    }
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
        let (fn_globals, fn_privates, fn_workgroups, fn_sizes_buf, from_scope) =
            if let Some(sc) = self.fn_scopes.get_mut(&f.name) {
                (
                    std::mem::take(&mut sc.globals), std::mem::take(&mut sc.private_globals),
                    std::mem::take(&mut sc.workgroup_globals), sc.sizes_buffer, true,
                )
            } else if stage.is_some() {
                (
                    std::mem::take(&mut self.globals), std::mem::take(&mut self.private_globals),
                    std::mem::take(&mut self.workgroup_globals), self.sizes_buffer, false,
                )
            } else {
                (Vec::new(), Vec::new(), Vec::new(), None, false)
            };
        self.write_global_params(&fn_globals, stage.is_some(), &mut first);
        if stage.is_none() {
            for pg in &fn_privates {
                if !first { self.out.push_str(", "); }
                first = false;
                let pname = self.resolve_private_name(pg);
                let pty = self.msl_type_resolved(&pg.ty);
                write!(self.out, "thread {pty}& {pname}").ok();
            }
            for (wname, wty) in &fn_workgroups {
                if !first { self.out.push_str(", "); }
                first = false;
                let param = self.resolve_workgroup_name(wname, wty);
                let ty_s = self.msl_type_resolved(wty);
                write!(self.out, "threadgroup {ty_s}& {param}").ok();
            }
        }
        if let Some(slot) = fn_sizes_buf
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
        let wg_li = if stage == Some(WgslStage::Compute) && !fn_workgroups.is_empty() {
            self.write_workgroup_params(&fn_workgroups, &mut first);
            Some(existing_local_idx_param(f, stage_in.as_ref(), &self.renames).unwrap_or_else(|| {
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
            self.write_workgroup_prologue(&fn_workgroups, wg_li.as_deref());
        }
        // Restore before emitting `pg.init` expressions, which may inspect `self.globals`.
        if from_scope {
            if let Some(sc) = self.fn_scopes.get_mut(&f.name) {
                (sc.globals, sc.workgroup_globals) = (fn_globals, fn_workgroups);
            }
        } else if stage.is_some() {
            (self.globals, self.workgroup_globals) = (fn_globals, fn_workgroups);
        }
        if stage.is_some() {
            for pg in &fn_privates {
                let var_name = self.resolve_private_name(pg);
                let init_str = pg
                    .init
                    .as_ref()
                    .map(|e| self.emit_expr_with_expected(e, scalar_of_type(&pg.ty)))
                    .unwrap_or_else(|| "{}".to_owned());
                writeln!(
                    self.out,
                    "    {} {var_name} = {init_str};",
                    self.msl_type_resolved(&pg.ty)
                )
                .ok();
            }
            if let Some(plan) = &stage_in {
                for line in &plan.unpacks {
                    writeln!(self.out, "    {line}").ok();
                }
            }
        }
        if from_scope {
            if let Some(sc) = self.fn_scopes.get_mut(&f.name) { sc.private_globals = fn_privates; }
        } else if stage.is_some() {
            self.private_globals = fn_privates;
        }
        for stmt in &f.body {
            self.write_stmt(stmt, 1, wrap_ret.as_ref());
        }
        self.out.push_str("}\n\n");
        Ok(())
    }

    fn record_local_ty(&mut self, name: &str, ty: Option<Type>) {
        self.set_local_ty(name, ty);
    }

    fn write_scoped_stmts(&mut self, stmts: &[Stmt], indent: usize, wrap_ret: Option<&RetWrap>) {
        let mark = self.enter_local_scope();
        for s in stmts {
            self.write_stmt(s, indent, wrap_ret);
        }
        self.leave_local_scope(mark);
    }

    fn write_stmt(&mut self, stmt: &Stmt, indent: usize, wrap_ret: Option<&RetWrap>) {
        let pad = Indent(indent);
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
                if ty_str.ends_with('*') {
                    writeln!(self.out, "{pad}{ty_str} const {msl_name} = {rhs};").ok();
                } else {
                    writeln!(self.out, "{pad}const {ty_str} {msl_name} = {rhs};").ok();
                }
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
                self.set_rta_alias(name, None);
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
                let l = self.emit_lvalue_expr(lhs);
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
                let mark = self.enter_local_scope();
                let init_s = init.as_deref().map(|s| self.inline_simple_stmt(s)).unwrap_or_default();
                let cond_s = cond.as_ref().map(|e| self.emit_expr(e)).unwrap_or_default();
                let upd_s = update.as_deref().map(|s| self.inline_simple_stmt(s)).unwrap_or_default();
                writeln!(self.out, "{pad}for ({init_s}; {cond_s}; {upd_s}) {{").ok();
                self.continuing_stack.push(LoopFrame::Plain);
                self.write_scoped_stmts(body, indent + 1, wrap_ret);
                self.continuing_stack.pop();
                self.leave_local_scope(mark);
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
                    self.write_loop_with_continuing(body, cont, indent, wrap_ret);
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
                let declared = ty.as_ref().and_then(|t| self.resolve_type_expr(t));
                let exp = declared.as_ref().and_then(scalar_of_type);
                let resolved_ty = declared.or_else(|| init.as_ref().and_then(|e| self.resolve_msl_expr_type(e, exp)));
                let ty_str = self.msl_local_type_for_init(ty.as_ref(), init_u.as_ref());
                let rhs = init.as_ref().map(|e| self.emit_expr_with_expected(e, exp));
                let msl_name = self.bind_local(name, if rhs.is_some() { init_u } else { None });
                self.record_local_ty(name, resolved_ty);
                self.set_rta_alias(name, None);
                if let Some(rhs) = rhs {
                    format!("{ty_str} {msl_name} = {rhs}")
                } else {
                    format!("{ty_str} {msl_name} = {{}}")
                }
            }
            Stmt::Assign { lhs, op, rhs, .. } => self.emit_assign_expr(lhs, *op, rhs),
            Stmt::IncrDecr { lhs, incr, .. } => {
                format!("{}{}", self.emit_lvalue_expr(lhs), if *incr { "++" } else { "--" })
            }
            Stmt::Expr(e) => self.emit_expr(e),
            _ => String::new(),
        }
    }

    pub(super) fn emit_expr(&self, expr: &Expr) -> String {
        self.emit_expr_with_expected(expr, None)
    }

}
