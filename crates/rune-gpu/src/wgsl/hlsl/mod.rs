//! Zero-dependency WGSL -> HLSL SM 5.1 translator matching `Dx12PipelineLayout`'s deterministic
//! `RootSignatureBindings` (`crates/rune-gpu/src/dx12/pipeline/mod.rs`).

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use super::ast::*;
use super::check::{Type, ValidatedModule};
mod bindings;
mod builtins;
mod helpers;
mod io;
mod matrix;
mod storage;
mod texture;
#[cfg(test)]
mod binding_tests;
#[cfg(test)]
mod codegen_tests;
use bindings::{
    Reachability, collect_reachability, collect_stmt_local_names, topo_sorted_reachable_helpers,
};
use helpers::*;
use io::{hlsl_param_io, hlsl_return_io};
use super::{WgslError, WgslStage};

/// Options controlling WGSL -> HLSL SM 5.1 translation.
#[derive(Clone, Debug, Default)]
pub struct HlslOptions {
    /// Explicit `(group, binding) -> (space, register)` overrides matching `RootSignatureBindings`.
    /// For sampler groups in `sampler_index_buffers`, `register` is the `_SamplerIdx_<group>` ordinal.
    pub resource_map: BTreeMap<(u32, u32), (u32, u32)>,
    /// Optional `group -> (space, register)` for DX12 dynamic sampler index SRVs.
    pub sampler_index_buffers: BTreeMap<u32, (u32, u32)>,
    /// Optional immediate root constant `(space, register)` (defaults to `(0, 0)` when present).
    pub immediates_register: Option<(u32, u32)>,
    /// Optional `override` constant values (`name -> f64`).
    pub overrides: BTreeMap<String, f64>,
    /// Optional single entry point to emit (all entry points emitted when `None`).
    pub entry_point: Option<String>,
}

/// Translated HLSL SM 5.1 source + reflected entry-point profiles.
#[derive(Clone, Debug)]
pub struct HlslOutput {
    pub source: String,
    pub entry_points: Vec<(String, WgslStage, &'static str)>,
}

pub fn emit_hlsl(module: &ValidatedModule, opts: &HlslOptions) -> Result<HlslOutput, WgslError> {
    let mut w = HlslWriter::new(module, opts);
    w.write_module()?;
    let eps = module
        .entry_points()
        .iter()
        .filter(|e| opts.entry_point.as_deref().is_none_or(|n| n == e.name))
        .map(|e| {
            let prof = match e.stage {
                WgslStage::Vertex => "vs_5_1",
                WgslStage::Fragment => "ps_5_1",
                WgslStage::Compute => "cs_5_1",
            };
            (e.name.clone(), e.stage, prof)
        })
        .collect();
    Ok(HlslOutput { source: w.out, entry_points: eps })
}

pub(super) struct HlslWriter<'a> {
    pub(super) module: &'a ValidatedModule,
    pub(super) opts: &'a HlslOptions,
    reachable: Reachability,
    pub(super) out: String,
    pub(super) struct_names: HashSet<String>,
    pub(super) io_struct_kinds: HashMap<String, IoKind>,
    pub(super) buffer_structs: HashSet<String>,
    /// Storage buffer globals lowered to DX12 raw `ByteAddressBuffer` / `RWByteAddressBuffer`.
    pub(super) raw_storage: HashMap<String, Type>,
    pub(super) global_array_elems: HashMap<String, String>,
    pub(super) locals: HashMap<String, String>,
    pub(super) local_array_elems: HashMap<String, String>,
    local_renames: HashMap<String, String>,
    reserved_names: HashSet<String>,
    local_rename_counter: u64,
    pub(super) const_map: HashMap<&'a str, &'a ConstDecl>,
    pub(super) const_types_cache: RefCell<HashMap<String, String>>,
    pub(super) const_array_cache: RefCell<HashMap<&'a str, Option<(String, u32)>>>,
    pub(super) const_visiting: RefCell<HashSet<String>>,
    continuing_stack: Vec<HlslLoopFrame>,
    pub(super) in_function_body: bool,
    pub(super) hoisted_stmts: RefCell<Vec<String>>,
    temp_counter: Cell<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum IoKind {
    VertexInput,
    InterStage,
    FragmentOutput,
}

impl<'a> HlslWriter<'a> {
    pub(super) fn new(module: &'a ValidatedModule, opts: &'a HlslOptions) -> Self {
        let struct_names = module.structs().keys().cloned().collect();
        let mut io_struct_kinds = HashMap::new();
        for f in &module.ast.functions {
            let Some(st) = entry_stage(&f.attrs) else { continue };
            for p in &f.params {
                if let TypeExpr::Named(sn) = &p.ty
                    && module.structs().contains_key(sn)
                {
                    let kind = match st {
                        WgslStage::Vertex => IoKind::VertexInput,
                        _ => IoKind::InterStage,
                    };
                    io_struct_kinds.insert(sn.clone(), kind);
                }
            }
            if let Some(TypeExpr::Named(sn)) = &f.return_ty
                && module.structs().contains_key(sn)
            {
                let kind = match st {
                    WgslStage::Fragment => IoKind::FragmentOutput,
                    _ => IoKind::InterStage,
                };
                io_struct_kinds.insert(sn.clone(), kind);
            }
        }
        let reachable = collect_reachability(module, opts.entry_point.as_deref());
        let mut buffer_structs = HashSet::new();
        let mut raw_storage = HashMap::new();
        for g in module.globals() {
            if matches!(g.space, AddressSpace::Uniform | AddressSpace::Immediate) {
                collect_hlsl_buffer_structs(&g.ty, module, &mut buffer_structs);
            }
            if g.space == AddressSpace::Storage && reachable.includes_global(&g.name) {
                raw_storage.insert(g.name.clone(), g.ty.clone());
            }
        }
        let const_map = module.ast.consts.iter().map(|c| (c.name.as_str(), c)).collect();
        Self {
            module,
            opts,
            reachable,
            out: String::with_capacity(4096),
            struct_names,
            io_struct_kinds,
            buffer_structs,
            raw_storage,
            global_array_elems: HashMap::new(),
            locals: HashMap::new(),
            local_array_elems: HashMap::new(),
            local_renames: HashMap::new(),
            reserved_names: HashSet::new(),
            local_rename_counter: 0,
            const_map,
            const_types_cache: RefCell::new(HashMap::new()),
            const_array_cache: RefCell::new(HashMap::new()),
            const_visiting: RefCell::new(HashSet::new()),
            continuing_stack: Vec::new(),
            in_function_body: false,
            hoisted_stmts: RefCell::new(Vec::new()),
            temp_counter: Cell::new(0),
        }
    }

    pub(super) fn alloc_temp(&self, prefix: &str) -> String {
        loop {
            let id = self.temp_counter.get();
            self.temp_counter.set(id + 1);
            let candidate = format!("{prefix}_{id}");
            if !self.reserved_names.contains(&candidate) {
                return candidate;
            }
        }
    }

    fn take_hoisted(&self) -> Vec<String> {
        std::mem::take(&mut *self.hoisted_stmts.borrow_mut())
    }

    fn write_hoisted(&mut self, stmts: &[String], pad: &str) {
        for s in stmts {
            writeln!(self.out, "{pad}{s}").ok();
        }
    }

    fn flush_hoisted(&mut self, pad: &str) {
        let stmts = self.take_hoisted();
        self.write_hoisted(&stmts, pad);
    }

    fn alloc_continuing_flag(&mut self) -> String {
        if self.reserved_names.insert("_rune_cont".to_owned()) {
            return "_rune_cont".to_owned();
        }
        let mut n = 1usize;
        loop {
            let candidate = format!("_rune_cont_{n}");
            if self.reserved_names.insert(candidate.clone()) {
                return candidate;
            }
            n += 1;
        }
    }

    fn active_continuing_flag(&self) -> Option<String> {
        match self.continuing_stack.last() {
            Some(HlslLoopFrame::Continuing(flag) | HlslLoopFrame::SwitchInContinuing(flag)) => {
                Some(flag.clone())
            }
            _ => None,
        }
    }

    fn write_module(&mut self) -> Result<(), WgslError> {
        self.out.push_str("#pragma pack_matrix(row_major)\n\n");
        self.write_texture_dim_helpers();
        self.write_builtin_helpers();

        self.write_consts_and_overrides()?;

        self.write_cbuffer_mat_elem_helpers();
        for s in &self.module.ast.structs {
            self.write_struct(s);
        }
        self.write_raw_storage_mat_helpers();
        self.write_raw_storage_struct_helpers();
        self.write_globals()?;

        for f in topo_sorted_reachable_helpers(&self.module.ast.functions, &self.reachable) {
            self.write_function(f, None)?;
        }
        for f in &self.module.ast.functions {
            if let Some(stage) = entry_stage(&f.attrs) {
                if self.opts.entry_point.as_deref().is_some_and(|n| n != f.name) {
                    continue;
                }
                self.write_function(f, Some(stage))?;
            }
        }
        Ok(())
    }

    fn write_function(&mut self, f: &FnDecl, stage: Option<WgslStage>) -> Result<(), WgslError> {
        self.locals.clear();
        self.local_array_elems.clear();
        self.local_renames.clear();
        self.reserved_names.clear();
        self.local_rename_counter = 0;
        self.continuing_stack.clear();
        self.hoisted_stmts.borrow_mut().clear();
        self.temp_counter.set(0);
        for g in self.module.globals() {
            self.reserved_names.insert(g.name.clone());
            self.reserved_names.insert(hlsl_ident(&g.name));
        }
        for c in &self.module.ast.consts {
            self.reserved_names.insert(c.name.clone());
            self.reserved_names.insert(hlsl_ident(&c.name));
        }
        for o in &self.module.ast.overrides {
            self.reserved_names.insert(o.name.clone());
            self.reserved_names.insert(hlsl_ident(&o.name));
        }
        for s in &self.module.ast.structs {
            self.reserved_names.insert(s.name.clone());
        }
        for decl in &self.module.ast.functions {
            self.reserved_names.insert(decl.name.clone());
            self.reserved_names.insert(hlsl_ident(&decl.name));
        }
        for p in &f.params {
            self.reserved_names.insert(p.name.clone());
            self.reserved_names.insert(hlsl_ident(&p.name));
        }
        collect_stmt_local_names(&f.body, &mut self.reserved_names);
        let ep = if stage.is_some() { self.module.entry_point(&f.name) } else { None };
        if stage == Some(WgslStage::Compute)
            && let Some(ep) = ep
        {
            let [x, y, z] = ep.workgroup_size;
            writeln!(self.out, "[numthreads({x}, {y}, {z})]").ok();
        }
        let ret_ty = f
            .return_ty
            .as_ref()
            .map(|t| self.hlsl_type_expr(t))
            .unwrap_or_else(|| "void".to_owned());
        let (ret_mod, ret_sem) = if let Some(st) = stage {
            hlsl_return_io(ep.and_then(|e| e.output.as_ref()), &f.return_attrs, st)
        } else {
            ("", String::new())
        };
        let fn_name = if stage.is_some() { f.name.clone() } else { hlsl_ident(&f.name) };
        write!(self.out, "{ret_mod}{ret_ty} {fn_name}(").ok();
        for (idx, p) in f.params.iter().enumerate() {
            if idx > 0 {
                self.out.push_str(", ");
            }
            let ty = self.hlsl_type_expr(&p.ty);
            self.locals.insert(p.name.clone(), ty.clone());
            let (mods, sem) = if let Some(st) = stage {
                hlsl_param_io(ep.and_then(|e| e.inputs.get(idx)), &p.attrs, st)
            } else {
                ("", String::new())
            };
            write!(self.out, "{mods}{ty} {}{sem}", hlsl_ident(&p.name)).ok();
        }
        writeln!(self.out, "){ret_sem} {{").ok();
        self.in_function_body = true;
        for stmt in &f.body {
            self.write_stmt(stmt, 1)?;
        }
        self.in_function_body = false;
        if f.return_ty.is_some()
            && ret_ty != "void"
            && !matches!(f.body.last(), Some(Stmt::Return { .. }))
        {
            writeln!(self.out, "    return ({ret_ty})0;").ok();
        }
        self.out.push_str("}\n\n");
        Ok(())
    }

    fn alloc_local_ident(&mut self, name: &str) -> String {
        let shadows = self.locals.contains_key(name)
            || self.local_array_elems.contains_key(name)
            || self
                .module
                .globals()
                .iter()
                .any(|g| g.name == name && self.reachable.includes_global(&g.name))
            || self.const_map.contains_key(name)
            || self.module.ast.overrides.iter().any(|o| o.name == name);
        if !shadows {
            self.local_renames.remove(name);
            return hlsl_ident(name);
        }
        loop {
            let candidate = format!("_rune_loc_{name}_{}", self.local_rename_counter);
            self.local_rename_counter += 1;
            if self.reserved_names.insert(candidate.clone()) {
                self.local_renames.insert(name.to_owned(), candidate.clone());
                return candidate;
            }
        }
    }

    pub(super) fn emit_local_ident(&self, name: &str) -> String {
        self.local_renames.get(name).cloned().unwrap_or_else(|| hlsl_ident(name))
    }

    fn write_scoped_stmts(&mut self, stmts: &[Stmt], indent: usize) -> Result<(), WgslError> {
        let saved_locals = self.locals.clone();
        let saved_arrays = self.local_array_elems.clone();
        let saved_renames = self.local_renames.clone();
        for s in stmts {
            self.write_stmt(s, indent)?;
        }
        self.locals = saved_locals;
        self.local_array_elems = saved_arrays;
        self.local_renames = saved_renames;
        Ok(())
    }

    fn write_stmt(&mut self, stmt: &Stmt, indent: usize) -> Result<(), WgslError> {
        let pad = "    ".repeat(indent);
        match stmt {
            Stmt::Block(stmts) => {
                writeln!(self.out, "{pad}{{").ok();
                self.write_scoped_stmts(stmts, indent + 1)?;
                writeln!(self.out, "{pad}}}").ok();
            }
            Stmt::Let { name, ty, init, .. } | Stmt::Const { name, ty, init, .. } => {
                let decl = self.format_local_decl(name, ty.as_ref(), Some(init), true, "float")?;
                self.flush_hoisted(&pad);
                writeln!(self.out, "{pad}{decl};").ok();
            }
            Stmt::Var { name, ty, init, .. } => {
                let decl =
                    self.format_local_decl(name, ty.as_ref(), init.as_ref(), false, "float")?;
                self.flush_hoisted(&pad);
                writeln!(self.out, "{pad}{decl};").ok();
            }
            Stmt::Assign { lhs, op, rhs, .. } => {
                if let Some(store) = self.try_emit_raw_storage_store(lhs, *op, rhs) {
                    self.flush_hoisted(&pad);
                    writeln!(self.out, "{pad}{store};").ok();
                    return Ok(());
                }
                if let Some(split) = self.try_emit_split_mat_member_write(lhs, *op, rhs) {
                    self.flush_hoisted(&pad);
                    writeln!(self.out, "{pad}{split}").ok();
                    return Ok(());
                }
                let stmt_s = self.emit_assign_expr(lhs, *op, rhs);
                self.flush_hoisted(&pad);
                writeln!(self.out, "{pad}{stmt_s};").ok();
            }
            Stmt::PhonyAssign { rhs, .. } => {
                let r = self.emit_expr(rhs);
                self.flush_hoisted(&pad);
                if !r.is_empty() {
                    let ty = self.infer_hlsl_expr_type(rhs);
                    let is_struct = self.struct_names.contains(&ty)
                        || matches!(
                            ty.as_str(),
                            "_rune_atomic_cmp_exch_u32" | "_rune_atomic_cmp_exch_i32"
                        );
                    if is_struct {
                        writeln!(self.out, "{pad}{r};").ok();
                    } else {
                        writeln!(self.out, "{pad}(void)({r});").ok();
                    }
                }
            }
            Stmt::IncrDecr { lhs, incr, .. } => {
                let one = Expr::Lit(Literal::Int(1, Some('u')));
                let op = if *incr { AssignOp::Add } else { AssignOp::Sub };
                if let Some(store) = self.try_emit_raw_storage_store(lhs, op, &one) {
                    self.flush_hoisted(&pad);
                    writeln!(self.out, "{pad}{store};").ok();
                    return Ok(());
                }
                let l = self.emit_expr(lhs);
                self.flush_hoisted(&pad);
                writeln!(self.out, "{pad}{l}{};", if *incr { "++" } else { "--" }).ok();
            }
            Stmt::Return { value, .. } => match value {
                Some(v) => {
                    let e = self.emit_expr(v);
                    self.flush_hoisted(&pad);
                    writeln!(self.out, "{pad}return {e};").ok();
                }
                None => {
                    writeln!(self.out, "{pad}return;").ok();
                }
            },
            Stmt::If { cond, then_body, else_body, .. } => {
                let c = self.emit_expr(cond);
                self.flush_hoisted(&pad);
                writeln!(self.out, "{pad}if ({c}) {{").ok();
                self.write_scoped_stmts(then_body, indent + 1)?;
                if let Some(eb) = else_body {
                    writeln!(self.out, "{pad}}} else {{").ok();
                    self.write_scoped_stmts(eb, indent + 1)?;
                }
                writeln!(self.out, "{pad}}}").ok();
            }
            Stmt::For { init, cond, update, body, .. } => {
                self.write_for_stmt(init.as_deref(), cond.as_ref(), update.as_deref(), body, indent, &pad)?;
            }
            Stmt::While { cond, body, .. } => {
                let c = self.emit_expr(cond);
                let hoisted = self.take_hoisted();
                if hoisted.is_empty() {
                    writeln!(self.out, "{pad}while ({c}) {{").ok();
                } else {
                    let inner_pad = "    ".repeat(indent + 1);
                    writeln!(self.out, "{pad}while (true) {{").ok();
                    self.write_hoisted(&hoisted, &inner_pad);
                    writeln!(self.out, "{inner_pad}if (!({c})) {{ break; }}").ok();
                }
                self.continuing_stack.push(HlslLoopFrame::Plain);
                self.write_scoped_stmts(body, indent + 1)?;
                self.continuing_stack.pop();
                writeln!(self.out, "{pad}}}").ok();
            }
            Stmt::Loop { body, continuing, .. } => {
                writeln!(self.out, "{pad}while (true) {{").ok();
                if let Some(cont) = continuing {
                    self.write_loop_with_continuing(body, cont, indent)?;
                } else {
                    self.continuing_stack.push(HlslLoopFrame::Plain);
                    self.write_scoped_stmts(body, indent + 1)?;
                    self.continuing_stack.pop();
                }
                writeln!(self.out, "{pad}}}").ok();
            }
            Stmt::Switch { selector, cases, .. } => {
                let cont_flag = self.active_continuing_flag();
                if let Some(flag) = &cont_flag {
                    self.continuing_stack.push(HlslLoopFrame::SwitchInContinuing(flag.clone()));
                }
                let sel = self.emit_expr(selector);
                self.flush_hoisted(&pad);
                writeln!(self.out, "{pad}switch ({sel}) {{").ok();
                for case in cases {
                    for s in &case.selectors {
                        let prev = self.in_function_body;
                        self.in_function_body = false;
                        let sv = self.emit_expr(s);
                        self.in_function_body = prev;
                        writeln!(self.out, "{pad}    case {sv}:").ok();
                    }
                    if case.is_default {
                        writeln!(self.out, "{pad}    default:").ok();
                    }
                    writeln!(self.out, "{pad}    {{").ok();
                    self.write_scoped_stmts(&case.body, indent + 2)?;
                    if matches!(
                        case.body.last(),
                        Some(Stmt::Return { .. } | Stmt::Break(_) | Stmt::Continue(_))
                    ) {
                        writeln!(self.out, "{pad}    }}").ok();
                    } else {
                        writeln!(self.out, "{pad}        break;\n{pad}    }}").ok();
                    }
                }
                writeln!(self.out, "{pad}}}").ok();
                if let Some(flag) = cont_flag {
                    self.continuing_stack.pop();
                    writeln!(self.out, "{pad}if ({flag}) {{ break; }}").ok();
                }
            }
            Stmt::Break(_) => {
                writeln!(self.out, "{pad}break;").ok();
            }
            Stmt::Continue(_) => {
                if let Some(flag) = self.active_continuing_flag() {
                    writeln!(self.out, "{pad}{flag} = true; break;").ok();
                } else {
                    writeln!(self.out, "{pad}continue;").ok();
                }
            }
            Stmt::Discard(_) => {
                writeln!(self.out, "{pad}discard;").ok();
            }
            Stmt::Expr(e) => {
                let s = self.emit_expr(e);
                self.flush_hoisted(&pad);
                if !s.is_empty() {
                    writeln!(self.out, "{pad}{s};").ok();
                }
            }
        }
        Ok(())
    }

    fn write_for_stmt(
        &mut self,
        init: Option<&Stmt>,
        cond: Option<&Expr>,
        update: Option<&Stmt>,
        body: &[Stmt],
        indent: usize,
        pad: &str,
    ) -> Result<(), WgslError> {
        let saved_locals = self.locals.clone();
        let saved_arrays = self.local_array_elems.clone();
        let saved_renames = self.local_renames.clone();
        let init_s = match init {
            Some(s) => self.inline_simple_stmt(s)?,
            None => String::new(),
        };
        let init_hoisted = self.take_hoisted();
        let cond_s = cond.map(|e| self.emit_expr(e)).unwrap_or_default();
        let cond_hoisted = self.take_hoisted();
        let upd_s = match update {
            Some(s) => self.inline_simple_stmt(s)?,
            None => String::new(),
        };
        let upd_hoisted = self.take_hoisted();
        self.write_hoisted(&init_hoisted, pad);
        if cond_hoisted.is_empty() && upd_hoisted.is_empty() {
            writeln!(self.out, "{pad}for ({init_s}; {cond_s}; {upd_s}) {{").ok();
            self.continuing_stack.push(HlslLoopFrame::Plain);
            self.write_scoped_stmts(body, indent + 1)?;
            self.continuing_stack.pop();
        } else {
            let hdr_upd = if upd_hoisted.is_empty() { upd_s.as_str() } else { "" };
            let inner_pad = "    ".repeat(indent + 1);
            writeln!(self.out, "{pad}for ({init_s}; true; {hdr_upd}) {{").ok();
            self.write_hoisted(&cond_hoisted, &inner_pad);
            if !cond_s.is_empty() {
                writeln!(self.out, "{inner_pad}if (!({cond_s})) {{ break; }}").ok();
            }
            if upd_hoisted.is_empty() {
                self.continuing_stack.push(HlslLoopFrame::Plain);
                self.write_scoped_stmts(body, indent + 1)?;
                self.continuing_stack.pop();
            } else {
                let flag = self.alloc_continuing_flag();
                writeln!(self.out, "{inner_pad}bool {flag} = false;\n{inner_pad}do {{").ok();
                self.continuing_stack.push(HlslLoopFrame::Continuing(flag.clone()));
                self.write_scoped_stmts(body, indent + 2)?;
                self.continuing_stack.pop();
                writeln!(
                    self.out,
                    "{inner_pad}    {flag} = true;\n{inner_pad}}} while (false);\n{inner_pad}if (!{flag}) {{ break; }}"
                )
                .ok();
                self.write_hoisted(&upd_hoisted, &inner_pad);
                if !upd_s.is_empty() {
                    writeln!(self.out, "{inner_pad}{upd_s};").ok();
                }
            }
        }
        writeln!(self.out, "{pad}}}").ok();
        self.locals = saved_locals;
        self.local_array_elems = saved_arrays;
        self.local_renames = saved_renames;
        Ok(())
    }

    fn write_loop_with_continuing(
        &mut self,
        body: &[Stmt],
        cont: &[Stmt],
        indent: usize,
    ) -> Result<(), WgslError> {
        let flag = self.alloc_continuing_flag();
        let pre_pad = "    ".repeat(indent + 1);
        let body_pad = "    ".repeat(indent + 2);
        let saved_locals = self.locals.clone();
        let saved_arrays = self.local_array_elems.clone();
        let saved_renames = self.local_renames.clone();
        let saved_out = std::mem::take(&mut self.out);
        let mut pre_decls = Vec::new();
        self.continuing_stack.push(HlslLoopFrame::Continuing(flag.clone()));
        let mut body_res = Ok(());
        for s in body {
            let r = match s {
                Stmt::Let { name, ty, init, .. } | Stmt::Const { name, ty, init, .. } => {
                    self.emit_hoisted_loop_decl(name, ty.as_ref(), Some(init), &pre_pad, &body_pad, &mut pre_decls)
                }
                Stmt::Var { name, ty, init, .. } => {
                    self.emit_hoisted_loop_decl(name, ty.as_ref(), init.as_ref(), &pre_pad, &body_pad, &mut pre_decls)
                }
                other => self.write_stmt(other, indent + 2),
            };
            if r.is_err() {
                body_res = r;
                break;
            }
        }
        self.continuing_stack.pop();
        let body_out = std::mem::replace(&mut self.out, saved_out);
        body_res?;
        writeln!(self.out, "{pre_pad}bool {flag} = false;").ok();
        for d in &pre_decls {
            writeln!(self.out, "{d}").ok();
        }
        writeln!(self.out, "{pre_pad}do {{").ok();
        self.out.push_str(&body_out);
        writeln!(self.out, "{body_pad}{flag} = true;").ok();
        writeln!(self.out, "{pre_pad}}} while (false);").ok();
        writeln!(self.out, "{pre_pad}if (!{flag}) {{ break; }}").ok();
        self.continuing_stack.push(HlslLoopFrame::Plain);
        for s in cont {
            self.write_stmt(s, indent + 1)?;
        }
        self.continuing_stack.pop();
        self.locals = saved_locals;
        self.local_array_elems = saved_arrays;
        self.local_renames = saved_renames;
        Ok(())
    }

    fn emit_hoisted_loop_decl(
        &mut self,
        name: &str,
        ty: Option<&TypeExpr>,
        init: Option<&Expr>,
        pre_pad: &str,
        body_pad: &str,
        pre_decls: &mut Vec<String>,
    ) -> Result<(), WgslError> {
        if let Some((elem_ty, len)) = self.resolve_hlsl_array_spec(ty, init) {
            enum ArrInit { Elems(Vec<String>), Copy(String), Zero }
            let arr_init = match init {
                Some(Expr::Call { callee, args, .. }) if callee == "array" && !args.is_empty() => {
                    ArrInit::Elems(args.iter().map(|e| self.emit_expr(e)).collect())
                }
                Some(Expr::Call { callee, .. }) if callee == "array" => ArrInit::Zero,
                Some(other) => ArrInit::Copy(self.emit_expr(other)),
                None => ArrInit::Zero,
            };
            self.flush_hoisted(body_pad);
            let decl_name = self.alloc_local_ident(name);
            self.locals.remove(name);
            self.local_array_elems.insert(name.to_owned(), elem_ty.clone());
            pre_decls.push(format!("{pre_pad}{elem_ty} {decl_name}[{len}] = ({elem_ty}[{len}])0;"));
            match arr_init {
                ArrInit::Elems(elems) => {
                    for (i, ev) in elems.iter().enumerate() {
                        writeln!(self.out, "{body_pad}{decl_name}[{i}] = {ev};").ok();
                    }
                }
                ArrInit::Copy(src) => {
                    writeln!(self.out, "{body_pad}{decl_name} = {src};").ok();
                }
                ArrInit::Zero => {}
            }
            return Ok(());
        }
        if self.is_array_decl(ty, init) {
            return Err(WgslError::msg(format!(
                "HLSL: cannot determine constant length for array '{name}'"
            )));
        }
        let ty_str = ty
            .map(|t| self.hlsl_type_expr(t))
            .or_else(|| init.map(|e| self.infer_hlsl_expr_type(e)))
            .unwrap_or_else(|| "float".to_owned());
        let rhs = init.map(|e| self.emit_expr(e));
        self.flush_hoisted(body_pad);
        let decl_name = self.alloc_local_ident(name);
        self.local_array_elems.remove(name);
        self.locals.insert(name.to_owned(), ty_str.clone());
        pre_decls.push(format!("{pre_pad}{ty_str} {decl_name} = ({ty_str})0;"));
        if let Some(rhs) = rhs {
            writeln!(self.out, "{body_pad}{decl_name} = {rhs};").ok();
        }
        Ok(())
    }

    fn format_local_decl(
        &mut self,
        name: &str,
        ty: Option<&TypeExpr>,
        init: Option<&Expr>,
        is_const: bool,
        default_ty: &str,
    ) -> Result<String, WgslError> {
        let kw = if is_const { "const " } else { "" };
        if let Some((elem_ty, len, rhs)) = self.try_format_array_init(ty, init) {
            let decl_name = self.alloc_local_ident(name);
            self.locals.remove(name);
            self.local_array_elems.insert(name.to_owned(), elem_ty.clone());
            return Ok(format!("{kw}{elem_ty} {decl_name}[{len}] = {rhs}"));
        }
        if self.is_array_decl(ty, init) {
            return Err(WgslError::msg(format!(
                "HLSL: cannot determine constant length for array '{name}'"
            )));
        }
        let ty_str = ty
            .map(|t| self.hlsl_type_expr(t))
            .or_else(|| init.map(|e| self.infer_hlsl_expr_type(e)))
            .unwrap_or_else(|| default_ty.to_owned());
        let rhs = init.map(|e| self.emit_expr(e));
        let decl_name = self.alloc_local_ident(name);
        self.local_array_elems.remove(name);
        self.locals.insert(name.to_owned(), ty_str.clone());
        Ok(match rhs {
            Some(rhs) => format!("{kw}{ty_str} {decl_name} = {rhs}"),
            None => format!("{kw}{ty_str} {decl_name} = ({ty_str})0"),
        })
    }

    fn inline_simple_stmt(&mut self, stmt: &Stmt) -> Result<String, WgslError> {
        match stmt {
            Stmt::Var { name, ty, init, .. } => {
                self.format_local_decl(name, ty.as_ref(), init.as_ref(), false, "uint")
            }
            Stmt::Assign { lhs, op, rhs, .. } => {
                Ok(if let Some(store) = self.try_emit_raw_storage_store(lhs, *op, rhs) {
                    store
                } else {
                    self.emit_assign_expr(lhs, *op, rhs)
                })
            }
            Stmt::IncrDecr { lhs, incr, .. } => {
                Ok(format!("{}{}", self.emit_expr(lhs), if *incr { "++" } else { "--" }))
            }
            Stmt::Expr(e) => Ok(self.emit_expr(e)),
            _ => Ok(String::new()),
        }
    }
}
