//! Zero-dependency WGSL -> MSL 2.3–3.1 translator matching `crates/rune-gpu/src/metal/layout.rs`.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use super::ast::*;
use super::check::{Type, ValidatedModule, parse_mat_alias, parse_mat_dims};
mod helpers;
use helpers::*;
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
    let mut w = MslWriter::new(module, opts);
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
    helper_names: HashSet<String>,
    struct_names: HashSet<String>,
    pub(super) io_structs: HashMap<String, WgslStage>,
    pub(super) buffer_structs: HashSet<String>,
    pub(super) uniform_only_structs: HashSet<String>,
    pub(super) shared_uniform_structs: HashSet<String>,
    pub(super) locals: HashMap<String, Option<Type>>,
    /// Stack tracking loop/switch nesting for WGSL `continuing` block propagation on `continue`.
    continuing_stack: Vec<LoopFrame>,
}

impl<'a> MslWriter<'a> {
    fn new(module: &'a ValidatedModule, opts: &'a MslOptions) -> Self {
        let mut next_buf = 0u8;
        let mut next_tex = 0u8;
        let mut next_smp = 0u8;

        let has_imm = module
            .globals()
            .iter()
            .any(|g| g.space == AddressSpace::Immediate);
        let imm_slot = opts.immediates_buffer.unwrap_or(0);
        if has_imm && next_buf <= imm_slot {
            next_buf = imm_slot.saturating_add(1);
        }

        let mut globals = Vec::new();
        let mut workgroup_globals = Vec::new();
        for g in module.globals() {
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
                    Type::Sampler | Type::SamplerComparison => {
                        let s = next_smp;
                        next_smp = next_smp.saturating_add(1);
                        MslBindTarget { sampler: Some(s), ..Default::default() }
                    }
                    Type::Texture2d(_)
                    | Type::Texture3d(_)
                    | Type::Texture2dArray(_)
                    | Type::TextureCube(_)
                    | Type::TextureDepth2d
                    | Type::TextureStorage2d { .. } => {
                        let t = next_tex;
                        next_tex = next_tex.saturating_add(1);
                        MslBindTarget { texture: Some(t), ..Default::default() }
                    }
                    _ => {
                        let b = next_buf;
                        next_buf = next_buf.saturating_add(1);
                        let mutable = g.space == AddressSpace::Storage
                            && g.access != Some(AccessMode::Read);
                        MslBindTarget { buffer: Some(b), mutable, ..Default::default() }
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

        let struct_names = module.structs().keys().cloned().collect();
        let mut helper_names = HashSet::new();
        let mut io_structs = HashMap::new();
        for f in &module.ast.functions {
            let stage = entry_stage(&f.attrs);
            if let Some(st) = stage {
                for p in &f.params {
                    if let TypeExpr::Named(sn) = &p.ty
                        && module.structs().contains_key(sn)
                    {
                        io_structs.insert(sn.clone(), st);
                    }
                }
            } else {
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
        Self {
            module,
            opts,
            out: String::with_capacity(4096),
            globals,
            workgroup_globals,
            helper_names,
            struct_names,
            io_structs,
            buffer_structs,
            uniform_only_structs,
            shared_uniform_structs,
            locals: HashMap::new(),
            continuing_stack: Vec::new(),
        }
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

        // Functions (helpers first, then entry points)
        for f in &self.module.ast.functions {
            if entry_stage(&f.attrs).is_none() {
                self.write_function(f, None)?;
            }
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
        self.continuing_stack.clear();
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

        // Vertex single-@builtin(position) return needs a tiny wrapper struct in MSL.
        let bare_vs_pos = stage == Some(WgslStage::Vertex)
            && f.return_attrs.iter().any(|a| a.name == "builtin");
        let actual_ret = if bare_vs_pos {
            let wrap = format!("_RuneVsOut_{}", f.name);
            writeln!(self.out, "struct {wrap} {{ {ret_ty} _pos [[position]]; }};").ok();
            wrap
        } else {
            ret_ty
        };

        write!(self.out, "{stage_kw}{actual_ret} {}(", msl_fn_name(&f.name, stage.is_some())).ok();
        let mut first = true;
        for p in &f.params {
            if !first {
                self.out.push_str(", ");
            }
            first = false;
            self.locals.insert(p.name.clone(), None);
            let ty = self.msl_type_expr(&p.ty);
            let attr = if stage.is_some() {
                msl_param_attr(&p.attrs, &p.ty, &self.struct_names)
            } else {
                String::new()
            };
            write!(self.out, "{ty} {}{attr}", msl_ident(&p.name)).ok();
        }
        // Pass bound globals to both entry points (with [[buffer/texture/sampler]]) and helpers.
        for g in &self.globals {
            if !first {
                self.out.push_str(", ");
            }
            first = false;
            let decl = msl_global_param(g, stage.is_some(), &self.shared_uniform_structs);
            self.out.push_str(&decl);
        }
        self.out.push_str(") {\n");
        if stage == Some(WgslStage::Compute) {
            for (name, ty) in &self.workgroup_globals {
                writeln!(self.out, "    threadgroup {} {name};", msl_type_from_resolved(ty)).ok();
            }
        }
        let wrap_ret = if bare_vs_pos { Some(actual_ret) } else { None };
        for stmt in &f.body {
            self.write_stmt(stmt, 1, wrap_ret.as_deref());
        }
        self.out.push_str("}\n\n");
        Ok(())
    }

    fn write_stmt(&mut self, stmt: &Stmt, indent: usize, wrap_ret: Option<&str>) {
        let pad = "    ".repeat(indent);
        match stmt {
            Stmt::Block(stmts) => {
                let saved = self.locals.clone();
                writeln!(self.out, "{pad}{{").ok();
                for s in stmts {
                    self.write_stmt(s, indent + 1, wrap_ret);
                }
                self.locals = saved;
                writeln!(self.out, "{pad}}}").ok();
            }
            Stmt::Let { name, ty, init, .. } | Stmt::Const { name, ty, init, .. } => {
                let init_u = self.resolve_msl_uniform_type(init);
                let ty_str = self.msl_local_type_for_init(ty.as_ref(), init_u.as_ref());
                let rhs = self.emit_expr(init);
                self.locals.insert(name.clone(), init_u);
                writeln!(self.out, "{pad}const {ty_str} {} = {rhs};", msl_ident(name)).ok();
            }
            Stmt::Var { name, ty, init, .. } => {
                let init_u = init.as_ref().and_then(|e| self.resolve_msl_uniform_type(e));
                let ty_str = self.msl_local_type_for_init(ty.as_ref(), init_u.as_ref());
                if let Some(init) = init {
                    let rhs = self.emit_expr(init);
                    self.locals.insert(name.clone(), init_u);
                    writeln!(self.out, "{pad}{ty_str} {} = {rhs};", msl_ident(name)).ok();
                } else {
                    self.locals.insert(name.clone(), None);
                    writeln!(self.out, "{pad}{ty_str} {} = {{}};", msl_ident(name)).ok();
                }
            }
            Stmt::Assign { lhs, op, rhs, .. } => {
                let l = self.emit_expr(lhs);
                let r = self.emit_expr(rhs);
                writeln!(self.out, "{pad}{l} {} {r};", assign_op_str(*op)).ok();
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
                for s in then_body {
                    self.write_stmt(s, indent + 1, wrap_ret);
                }
                if let Some(eb) = else_body {
                    writeln!(self.out, "{pad}}} else {{").ok();
                    for s in eb {
                        self.write_stmt(s, indent + 1, wrap_ret);
                    }
                }
                writeln!(self.out, "{pad}}}").ok();
            }
            Stmt::For { init, cond, update, body, .. } => {
                let saved = self.locals.clone();
                let init_s = init.as_deref().map(|s| self.inline_simple_stmt(s)).unwrap_or_default();
                let cond_s = cond.as_ref().map(|e| self.emit_expr(e)).unwrap_or_default();
                let upd_s = update.as_deref().map(|s| self.inline_simple_stmt(s)).unwrap_or_default();
                writeln!(self.out, "{pad}for ({init_s}; {cond_s}; {upd_s}) {{").ok();
                self.continuing_stack.push(LoopFrame::Plain);
                for s in body {
                    self.write_stmt(s, indent + 1, wrap_ret);
                }
                self.continuing_stack.pop();
                self.locals = saved;
                writeln!(self.out, "{pad}}}").ok();
            }
            Stmt::While { cond, body, .. } => {
                let c = self.emit_expr(cond);
                writeln!(self.out, "{pad}while ({c}) {{").ok();
                self.continuing_stack.push(LoopFrame::Plain);
                for s in body {
                    self.write_stmt(s, indent + 1, wrap_ret);
                }
                self.continuing_stack.pop();
                writeln!(self.out, "{pad}}}").ok();
            }
            Stmt::Loop { body, continuing, .. } => {
                writeln!(self.out, "{pad}while (true) {{").ok();
                if let Some(cont) = continuing {
                    writeln!(self.out, "{pad}    bool _rune_cont = false;").ok();
                    writeln!(self.out, "{pad}    do {{").ok();
                    self.continuing_stack.push(LoopFrame::Continuing);
                    for s in body {
                        self.write_stmt(s, indent + 2, wrap_ret);
                    }
                    self.continuing_stack.pop();
                    writeln!(self.out, "{pad}        _rune_cont = true;").ok();
                    writeln!(self.out, "{pad}    }} while (false);").ok();
                    writeln!(self.out, "{pad}    if (!_rune_cont) {{ break; }}").ok();
                    self.continuing_stack.push(LoopFrame::Plain);
                    for s in cont {
                        self.write_stmt(s, indent + 1, wrap_ret);
                    }
                    self.continuing_stack.pop();
                } else {
                    self.continuing_stack.push(LoopFrame::Plain);
                    for s in body {
                        self.write_stmt(s, indent + 1, wrap_ret);
                    }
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
                    for st in &case.body {
                        self.write_stmt(st, indent + 2, wrap_ret);
                    }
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
                let ty_str = self.msl_local_type_for_init(ty.as_ref(), init_u.as_ref());
                let res = if let Some(init) = init {
                    format!("{ty_str} {} = {}", msl_ident(name), self.emit_expr(init))
                } else {
                    format!("{ty_str} {} = {{}}", msl_ident(name))
                };
                self.locals.insert(name.clone(), init_u);
                res
            }
            Stmt::Assign { lhs, op, rhs, .. } => {
                format!("{} {} {}", self.emit_expr(lhs), assign_op_str(*op), self.emit_expr(rhs))
            }
            Stmt::IncrDecr { lhs, incr, .. } => {
                format!("{}{}", self.emit_expr(lhs), if *incr { "++" } else { "--" })
            }
            Stmt::Expr(e) => self.emit_expr(e),
            _ => String::new(),
        }
    }

    fn emit_expr(&self, expr: &Expr) -> String {
        match expr {
            Expr::Lit(Literal::Bool(b)) => if *b { "true" } else { "false" }.to_owned(),
            Expr::Lit(Literal::Int(v, Some('u'))) => format!("{}u", *v as u32),
            Expr::Lit(Literal::Int(v, _)) => format!("{v}"),
            Expr::Lit(Literal::Float(v, sfx)) => format_msl_float(*v, *sfx),
            Expr::Ident(name) => msl_ident(name),
            Expr::Unary { op, expr } => {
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
        match callee {
            "textureSample" if a.len() >= 3 => format!("{}.sample({}, {})", a[0], a[1], a[2]),
            "textureSampleLevel" if a.len() >= 4 => {
                format!("{}.sample({}, {}, level({}))", a[0], a[1], a[2], a[3])
            }
            "textureLoad" if a.len() >= 3 => {
                format!("{}.read(uint2({}), uint({}))", a[0], a[1], a[2])
            }
            "textureStore" if a.len() >= 3 => {
                format!("{}.write({}, uint2({}))", a[0], a[2], a[1])
            }
            "textureDimensions" if a.len() >= 2 => {
                format!("uint2({}.get_width({}), {}.get_height({}))", a[0], a[1], a[0], a[1])
            }
            "textureDimensions" if !a.is_empty() => {
                format!("uint2({}.get_width(), {}.get_height())", a[0], a[0])
            }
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
                // Helper function call: append module globals
                if self.helper_names.contains(callee) && !self.globals.is_empty() {
                    let mut full = a;
                    for g in &self.globals {
                        full.push(g.name.clone());
                    }
                    return format!("{callee}({})", full.join(", "));
                }
                format!("{callee}({})", a.join(", "))
            }
        }
    }

    fn msl_ctor_name(&self, callee: &str, template_args: &[TemplateArg]) -> Option<String> {
        match callee {
            "f32" => Some("float".to_owned()),
            "f16" => Some("half".to_owned()),
            "u32" => Some("uint".to_owned()),
            "i32" => Some("int".to_owned()),
            "bool" => Some("bool".to_owned()),
            "vec2f" => Some("float2".to_owned()),
            "vec3f" => Some("float3".to_owned()),
            "vec4f" => Some("float4".to_owned()),
            "vec2u" => Some("uint2".to_owned()),
            "vec3u" => Some("uint3".to_owned()),
            "vec4u" => Some("uint4".to_owned()),
            "vec2i" => Some("int2".to_owned()),
            "vec3i" => Some("int3".to_owned()),
            "vec4i" => Some("int4".to_owned()),
            "vec2h" => Some("half2".to_owned()),
            "vec3h" => Some("half3".to_owned()),
            "vec4h" => Some("half4".to_owned()),
            "vec2" | "vec3" | "vec4" => {
                let n = &callee[3..4];
                let scalar = match template_args.first() {
                    Some(TemplateArg::Type(t)) => self.msl_type_expr(t),
                    _ => "float".to_owned(),
                };
                Some(format!("{scalar}{n}"))
            }
            other => {
                if let Some((c, r, s)) = parse_mat_alias(other) {
                    Some(format!("{}{c}x{r}", msl_scalar(s)))
                } else if let Some((c, r)) = parse_mat_dims(other) {
                    let scalar = match template_args.first() {
                        Some(TemplateArg::Type(t)) => self.msl_type_expr(t),
                        _ => "float".to_owned(),
                    };
                    Some(format!("{scalar}{c}x{r}"))
                } else {
                    self.module.aliases.get(other).map(msl_type_from_resolved)
                }
            }
        }
    }

    pub(super) fn msl_type_expr(&self, ty: &TypeExpr) -> String {
        match ty {
            TypeExpr::Named(n) => {
                if let Some(aliased) = self.module.aliases.get(n) {
                    return msl_type_from_resolved(aliased);
                }
                match n.as_str() {
                    "f32" => "float".to_owned(),
                    "f16" => "half".to_owned(),
                    "u32" => "uint".to_owned(),
                    "i32" => "int".to_owned(),
                    "bool" => "bool".to_owned(),
                    "vec2f" => "float2".to_owned(),
                    "vec3f" => "float3".to_owned(),
                    "vec4f" => "float4".to_owned(),
                    "vec2u" => "uint2".to_owned(),
                    "vec3u" => "uint3".to_owned(),
                    "vec4u" => "uint4".to_owned(),
                    "vec2i" => "int2".to_owned(),
                    "vec3i" => "int3".to_owned(),
                    "vec4i" => "int4".to_owned(),
                    "vec2h" => "half2".to_owned(),
                    "vec3h" => "half3".to_owned(),
                    "vec4h" => "half4".to_owned(),
                    "sampler" | "sampler_comparison" => "sampler".to_owned(),
                    "texture_depth_2d" => "depth2d<float>".to_owned(),
                    other => parse_mat_alias(other)
                        .map_or_else(|| other.to_owned(), |(c, r, s)| format!("{}{c}x{r}", msl_scalar(s))),
                }
            }
            TypeExpr::Template { name, args } => match name.as_str() {
                "vec2" | "vec3" | "vec4" => {
                    let s = match args.first() {
                        Some(TemplateArg::Type(t)) => self.msl_type_expr(t),
                        _ => "float".to_owned(),
                    };
                    format!("{s}{}", &name[3..4])
                }
                _ if parse_mat_dims(name).is_some() => {
                    let s = match args.first() {
                        Some(TemplateArg::Type(t)) => self.msl_type_expr(t),
                        _ => "float".to_owned(),
                    };
                    format!("{s}{}", &name[3..])
                }
                "array" => {
                    let elem = match args.first() {
                        Some(TemplateArg::Type(t)) => self.msl_type_expr(t),
                        _ => "float".to_owned(),
                    };
                    match args.get(1) {
                        Some(TemplateArg::Expr(e)) => {
                            format!("metal::array<{elem}, {}>", self.emit_expr(e))
                        }
                        _ => format!("{elem}*"),
                    }
                }
                "atomic" => match args.first() {
                    Some(TemplateArg::Type(TypeExpr::Named(n))) if n == "i32" => "atomic_int".to_owned(),
                    _ => "atomic_uint".to_owned(),
                },
                "texture_2d" => {
                    let s = match args.first() {
                        Some(TemplateArg::Type(t)) => self.msl_type_expr(t),
                        _ => "float".to_owned(),
                    };
                    format!("texture2d<{s}>")
                }
                "texture_3d" => {
                    let s = match args.first() {
                        Some(TemplateArg::Type(t)) => self.msl_type_expr(t),
                        _ => "float".to_owned(),
                    };
                    format!("texture3d<{s}>")
                }
                "texture_2d_array" => {
                    let s = match args.first() {
                        Some(TemplateArg::Type(t)) => self.msl_type_expr(t),
                        _ => "float".to_owned(),
                    };
                    format!("texture2d_array<{s}>")
                }
                _ => name.clone(),
            },
        }
    }
}
