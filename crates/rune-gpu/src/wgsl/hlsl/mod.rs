//! Zero-dependency WGSL -> HLSL SM 5.1 translator matching `Dx12PipelineLayout`'s deterministic
//! `RootSignatureBindings` (`crates/rune-gpu/src/dx12/pipeline/mod.rs`).

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use super::ast::*;
use super::check::{Type, ValidatedModule};
mod helpers;
mod matrix;
use helpers::*;
use matrix::*;
use super::{WgslError, WgslStage};

/// Options controlling WGSL -> HLSL SM 5.1 translation.
#[derive(Clone, Debug, Default)]
pub struct HlslOptions {
    /// Explicit `(group, binding) -> (space, register)` overrides matching `RootSignatureBindings`.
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
    opts: &'a HlslOptions,
    pub(super) out: String,
    pub(super) struct_names: HashSet<String>,
    pub(super) io_struct_kinds: HashMap<String, IoKind>,
    pub(super) buffer_structs: HashSet<String>,
    /// Storage buffer globals lowered to DX12 raw `ByteAddressBuffer` / `RWByteAddressBuffer`.
    pub(super) raw_storage: HashMap<String, Type>,
    pub(super) locals: HashMap<String, String>,
    pub(super) local_array_elems: HashMap<String, String>,
    pub(super) const_visiting: RefCell<HashSet<String>>,
    continuing_stack: Vec<HlslLoopFrame>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum IoKind {
    VertexInput,
    InterStage,
    FragmentOutput,
}

impl<'a> HlslWriter<'a> {
    fn new(module: &'a ValidatedModule, opts: &'a HlslOptions) -> Self {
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
        let mut buffer_structs = HashSet::new();
        let mut raw_storage = HashMap::new();
        for g in module.globals() {
            if matches!(g.space, AddressSpace::Uniform | AddressSpace::Immediate) {
                collect_hlsl_buffer_structs(&g.ty, module, &mut buffer_structs);
            }
            if g.space == AddressSpace::Storage {
                raw_storage.insert(g.name.clone(), g.ty.clone());
            }
        }
        Self {
            module,
            opts,
            out: String::with_capacity(4096),
            struct_names,
            io_struct_kinds,
            buffer_structs,
            raw_storage,
            locals: HashMap::new(),
            local_array_elems: HashMap::new(),
            const_visiting: RefCell::new(HashSet::new()),
            continuing_stack: Vec::new(),
        }
    }

    fn write_module(&mut self) -> Result<(), WgslError> {
        self.out.push_str("#pragma pack_matrix(row_major)\n\n");
        // Helper for `textureDimensions(tex)` on 2D textures.
        self.out.push_str(
            "uint2 _rune_tex_dims_2d(Texture2D<float4> t) {\n\
             \x20   uint w, h;\n\
             \x20   t.GetDimensions(w, h);\n\
             \x20   return uint2(w, h);\n\
             }\n\
             uint2 _rune_tex_dims_2d_lod(Texture2D<float4> t, uint lod) {\n\
             \x20   uint w, h, levels;\n\
             \x20   t.GetDimensions(lod, w, h, levels);\n\
             \x20   return uint2(w, h);\n\
             }\n\n",
        );
        if module_calls_builtin(&self.module.ast, "sign") {
            self.out.push_str(HLSL_SIGN_HELPERS);
        }

        // Top-level constants (topological order so chained consts compile in FXC)
        for c in topo_sorted_consts(&self.module.ast.consts) {
            let ty_str = c
                .ty
                .as_ref()
                .map(|t| self.hlsl_type_expr(t))
                .unwrap_or_else(|| self.infer_hlsl_expr_type(&c.init));
            let expr = self.emit_expr(&c.init);
            writeln!(self.out, "static const {ty_str} {} = {expr};", c.name).ok();
        }
        for o in &self.module.ast.overrides {
            let ty_str = o
                .ty
                .as_ref()
                .map(|t| self.hlsl_type_expr(t))
                .or_else(|| self.module.overrides.get(&o.name).map(|(t, _)| hlsl_type_from_resolved(t)))
                .unwrap_or_else(|| "float".to_owned());
            let val = if let Some(&v) = self.opts.overrides.get(&o.name) {
                match ty_str.as_str() {
                    "bool" => if v != 0.0 { "true".to_owned() } else { "false".to_owned() },
                    "uint" => format!("{}u", v as u32),
                    "int" => format!("{}", v as i32),
                    _ => format_hlsl_f32(v),
                }
            } else if let Some(init) = &o.init {
                self.emit_expr(init)
            } else {
                "0".to_owned()
            };
            writeln!(self.out, "static const {ty_str} {} = {val};", o.name).ok();
        }
        if !self.module.ast.consts.is_empty() || !self.module.ast.overrides.is_empty() {
            self.out.push('\n');
        }

        // Wrapper element structs for `array<matCx2<T>, N>` in uniform/immediate cbuffers
        self.write_cbuffer_mat_elem_helpers();

        // Structs + constructor helpers (`_ctor_Name(...)`) with exact WGSL cbuffer padding
        for s in &self.module.ast.structs {
            self.write_struct(s);
        }

        // P1.5: Raw ByteAddressBuffer/RWByteAddressBuffer matrix and struct load/store helpers
        self.write_raw_storage_mat_helpers();
        self.write_raw_storage_struct_helpers();

        // Bound globals matching `Dx12PipelineLayout` register cursors
        self.write_globals();

        // Functions (helpers then entry points)
        for f in &self.module.ast.functions {
            if entry_stage(&f.attrs).is_none() {
                self.write_function(f, None);
            }
        }
        for f in &self.module.ast.functions {
            if let Some(stage) = entry_stage(&f.attrs) {
                if self.opts.entry_point.as_deref().is_some_and(|n| n != f.name) {
                    continue;
                }
                self.write_function(f, Some(stage));
            }
        }
        Ok(())
    }

    fn write_globals(&mut self) {
        let mut cbv = (0u32, 0u32);
        let mut srv = (0u32, 0u32);
        let mut uav = (0u32, 0u32);
        let mut smp_reg = 0u32;

        let has_imm = self
            .module
            .globals()
            .iter()
            .any(|g| g.space == AddressSpace::Immediate);
        if has_imm {
            let (sp, reg) = self.opts.immediates_register.unwrap_or(cbv);
            for g in self.module.globals() {
                if g.space == AddressSpace::Immediate {
                    if let Type::Mat(c, 2, s) = g.ty {
                        emit_cbuffer_mat_cx2(&mut self.out, "_Imm", &g.name, reg, sp, c, s);
                    } else {
                        let ty = hlsl_type_from_resolved(&g.ty);
                        writeln!(
                            self.out,
                            "cbuffer _Imm_{} : register(b{reg}, space{sp}) {{ {ty} {}; }};",
                            g.name, g.name
                        )
                        .ok();
                    }
                }
            }
            cbv.0 += 1;
            cbv.1 += 1;
        }

        let use_heap = !self.opts.sampler_index_buffers.is_empty();
        if use_heap {
            self.out.push_str("SamplerState _SamplerHeap[2048] : register(s0, space0);\n");
            for (&group, &(sp, reg)) in &self.opts.sampler_index_buffers {
                writeln!(
                    self.out,
                    "StructuredBuffer<uint> _SamplerIdx_{group} : register(t{reg}, space{sp});"
                )
                .ok();
            }
        }

        let mut per_group_sampler: HashMap<u32, u32> = HashMap::new();
        for g in self.module.globals() {
            if g.space == AddressSpace::Immediate {
                continue;
            }
            if g.space == AddressSpace::Private {
                let ty = hlsl_type_from_resolved(&g.ty);
                writeln!(self.out, "static {ty} {};", g.name).ok();
                continue;
            }
            if g.space == AddressSpace::Workgroup {
                let ty = hlsl_type_from_resolved(&g.ty);
                writeln!(self.out, "groupshared {ty} {};", g.name).ok();
                continue;
            }
            let key = (g.group.unwrap_or(0), g.binding.unwrap_or(0));
            let explicit = self.opts.resource_map.get(&key).copied();
            match &g.ty {
                Type::Sampler | Type::SamplerComparison => {
                    if use_heap {
                        let idx = per_group_sampler.entry(key.0).or_insert(0);
                        writeln!(self.out, "#define {} _SamplerHeap[_SamplerIdx_{}[{}]]", g.name, key.0, *idx).ok();
                        *idx += 1;
                    } else {
                        let (sp, reg) = explicit.unwrap_or((key.0, smp_reg));
                        smp_reg += 1;
                        let st = if g.ty == Type::SamplerComparison {
                            "SamplerComparisonState"
                        } else {
                            "SamplerState"
                        };
                        writeln!(self.out, "{st} {} : register(s{reg}, space{sp});", g.name).ok();
                    }
                }
                Type::Texture2d(s) => {
                    let (sp, reg) = explicit.unwrap_or_else(|| { let c = srv; srv.1 += 1; c });
                    writeln!(
                        self.out,
                        "Texture2D<{}4> {} : register(t{reg}, space{sp});",
                        hlsl_scalar(*s),
                        g.name
                    )
                    .ok();
                }
                Type::Texture3d(s) => {
                    let (sp, reg) = explicit.unwrap_or_else(|| { let c = srv; srv.1 += 1; c });
                    writeln!(
                        self.out,
                        "Texture3D<{}4> {} : register(t{reg}, space{sp});",
                        hlsl_scalar(*s),
                        g.name
                    )
                    .ok();
                }
                Type::TextureStorage2d { .. } => {
                    let (sp, reg) = explicit.unwrap_or_else(|| { let c = uav; uav.1 += 1; c });
                    writeln!(
                        self.out,
                        "RWTexture2D<float4> {} : register(u{reg}, space{sp});",
                        g.name
                    )
                    .ok();
                }
                _ if g.space == AddressSpace::Uniform => {
                    let (sp, reg) = explicit.unwrap_or_else(|| { let c = cbv; cbv.1 += 1; c });
                    if let Type::Mat(c, 2, s) = g.ty {
                        emit_cbuffer_mat_cx2(&mut self.out, "_U", &g.name, reg, sp, c, s);
                    } else {
                        let ty = hlsl_type_from_resolved(&g.ty);
                        writeln!(
                            self.out,
                            "cbuffer _U_{} : register(b{reg}, space{sp}) {{ {ty} {}; }};",
                            g.name, g.name
                        )
                        .ok();
                    }
                }
                _ if g.space == AddressSpace::Storage => {
                    // Matches DX12 raw buffer views (`D3D12_BUFFER_{SRV,UAV}_FLAG_RAW`).
                    // Unannotated `var<storage>` defaults to read-only in WGSL.
                    if g.access != Some(AccessMode::ReadWrite) {
                        let (sp, reg) = explicit.unwrap_or_else(|| { let c = srv; srv.1 += 1; c });
                        writeln!(
                            self.out,
                            "ByteAddressBuffer {} : register(t{reg}, space{sp});",
                            hlsl_ident(&g.name)
                        )
                        .ok();
                    } else {
                        let (sp, reg) = explicit.unwrap_or_else(|| { let c = uav; uav.1 += 1; c });
                        writeln!(
                            self.out,
                            "RWByteAddressBuffer {} : register(u{reg}, space{sp});",
                            hlsl_ident(&g.name)
                        )
                        .ok();
                    }
                }
                _ => {}
            }
        }
        if !self.module.globals().is_empty() {
            self.out.push('\n');
        }
    }

    fn write_function(&mut self, f: &FnDecl, stage: Option<WgslStage>) {
        self.locals.clear();
        self.local_array_elems.clear();
        self.continuing_stack.clear();
        if stage == Some(WgslStage::Compute)
            && let Some(ep) = self.module.entry_point(&f.name)
        {
            let [x, y, z] = ep.workgroup_size;
            writeln!(self.out, "[numthreads({x}, {y}, {z})]").ok();
        }
        let ret_ty = f
            .return_ty
            .as_ref()
            .map(|t| self.hlsl_type_expr(t))
            .unwrap_or_else(|| "void".to_owned());
        let ret_sem = if let Some(st) = stage {
            hlsl_return_semantic(&f.return_attrs, st)
        } else {
            String::new()
        };
        write!(self.out, "{ret_ty} {}(", f.name).ok();
        for (idx, p) in f.params.iter().enumerate() {
            if idx > 0 {
                self.out.push_str(", ");
            }
            let ty = self.hlsl_type_expr(&p.ty);
            self.locals.insert(p.name.clone(), ty.clone());
            let sem = if let Some(st) = stage {
                hlsl_param_semantic(&p.attrs, st)
            } else {
                String::new()
            };
            write!(self.out, "{ty} {}{sem}", hlsl_ident(&p.name)).ok();
        }
        writeln!(self.out, "){ret_sem} {{").ok();
        for stmt in &f.body {
            self.write_stmt(stmt, 1);
        }
        self.out.push_str("}\n\n");
    }

    fn write_stmt(&mut self, stmt: &Stmt, indent: usize) {
        let pad = "    ".repeat(indent);
        match stmt {
            Stmt::Block(stmts) => {
                writeln!(self.out, "{pad}{{").ok();
                for s in stmts {
                    self.write_stmt(s, indent + 1);
                }
                writeln!(self.out, "{pad}}}").ok();
            }
            Stmt::Let { name, ty, init, .. } | Stmt::Const { name, ty, init, .. } => {
                if let Expr::Call { callee, template_args, args } = init
                    && callee == "array"
                {
                    let elem_ty = match template_args.first() {
                        Some(TemplateArg::Type(t)) => self.hlsl_type_expr(t),
                        _ => args
                            .first()
                            .map(|e| self.infer_hlsl_expr_type(e))
                            .unwrap_or_else(|| "float".to_owned()),
                    };
                    self.locals.remove(name);
                    self.local_array_elems.insert(name.clone(), elem_ty.clone());
                    let elems: Vec<String> = args.iter().map(|e| self.emit_expr(e)).collect();
                    writeln!(
                        self.out,
                        "{pad}const {elem_ty} {}[{}] = {{ {} }};",
                        hlsl_ident(name),
                        elems.len(),
                        elems.join(", ")
                    )
                    .ok();
                    return;
                }
                let ty_str = ty
                    .as_ref()
                    .map(|t| self.hlsl_type_expr(t))
                    .unwrap_or_else(|| self.infer_hlsl_expr_type(init));
                self.local_array_elems.remove(name);
                self.locals.insert(name.clone(), ty_str.clone());
                let rhs = self.emit_expr(init);
                writeln!(self.out, "{pad}const {ty_str} {} = {rhs};", hlsl_ident(name)).ok();
            }
            Stmt::Var { name, ty, init, .. } => {
                if let Some(Expr::Call { callee, template_args, args }) = init
                    && callee == "array"
                {
                    let elem_ty = match template_args.first() {
                        Some(TemplateArg::Type(t)) => self.hlsl_type_expr(t),
                        _ => args
                            .first()
                            .map(|e| self.infer_hlsl_expr_type(e))
                            .unwrap_or_else(|| "float".to_owned()),
                    };
                    self.locals.remove(name);
                    self.local_array_elems.insert(name.clone(), elem_ty.clone());
                    let elems: Vec<String> = args.iter().map(|e| self.emit_expr(e)).collect();
                    writeln!(
                        self.out,
                        "{pad}{elem_ty} {}[{}] = {{ {} }};",
                        hlsl_ident(name),
                        elems.len(),
                        elems.join(", ")
                    )
                    .ok();
                    return;
                }
                let ty_str = ty
                    .as_ref()
                    .map(|t| self.hlsl_type_expr(t))
                    .or_else(|| init.as_ref().map(|e| self.infer_hlsl_expr_type(e)))
                    .unwrap_or_else(|| "float".to_owned());
                self.local_array_elems.remove(name);
                self.locals.insert(name.clone(), ty_str.clone());
                if let Some(init) = init {
                    let rhs = self.emit_expr(init);
                    writeln!(self.out, "{pad}{ty_str} {} = {rhs};", hlsl_ident(name)).ok();
                } else {
                    writeln!(self.out, "{pad}{ty_str} {} = ({ty_str})0;", hlsl_ident(name)).ok();
                }
            }
            Stmt::Assign { lhs, op, rhs, .. } => {
                if let Some(store) = self.try_emit_raw_storage_store(lhs, *op, rhs) {
                    writeln!(self.out, "{pad}{store};").ok();
                    return;
                }
                if let Some(split) = self.try_emit_split_mat_member_write(lhs, *op, rhs) {
                    writeln!(self.out, "{pad}{split}").ok();
                    return;
                }
                let stmt_s = self.emit_assign_expr(lhs, *op, rhs);
                writeln!(self.out, "{pad}{stmt_s};").ok();
            }
            Stmt::PhonyAssign { rhs, .. } => {
                let r = self.emit_expr(rhs);
                writeln!(self.out, "{pad}(void)({r});").ok();
            }
            Stmt::IncrDecr { lhs, incr, .. } => {
                let one = Expr::Lit(Literal::Int(1, Some('u')));
                let op = if *incr { AssignOp::Add } else { AssignOp::Sub };
                if let Some(store) = self.try_emit_raw_storage_store(lhs, op, &one) {
                    writeln!(self.out, "{pad}{store};").ok();
                    return;
                }
                let l = self.emit_expr(lhs);
                writeln!(self.out, "{pad}{l}{};", if *incr { "++" } else { "--" }).ok();
            }
            Stmt::Return { value, .. } => match value {
                Some(v) => {
                    let e = self.emit_expr(v);
                    writeln!(self.out, "{pad}return {e};").ok();
                }
                None => {
                    writeln!(self.out, "{pad}return;").ok();
                }
            },
            Stmt::If { cond, then_body, else_body, .. } => {
                let c = self.emit_expr(cond);
                writeln!(self.out, "{pad}if ({c}) {{").ok();
                for s in then_body {
                    self.write_stmt(s, indent + 1);
                }
                if let Some(eb) = else_body {
                    writeln!(self.out, "{pad}}} else {{").ok();
                    for s in eb {
                        self.write_stmt(s, indent + 1);
                    }
                }
                writeln!(self.out, "{pad}}}").ok();
            }
            Stmt::For { init, cond, update, body, .. } => {
                let init_s = init
                    .as_deref()
                    .map(|s| self.inline_simple_stmt(s))
                    .unwrap_or_default();
                let cond_s = cond.as_ref().map(|e| self.emit_expr(e)).unwrap_or_default();
                let upd_s = update
                    .as_deref()
                    .map(|s| self.inline_simple_stmt(s))
                    .unwrap_or_default();
                writeln!(self.out, "{pad}for ({init_s}; {cond_s}; {upd_s}) {{").ok();
                self.continuing_stack.push(HlslLoopFrame::Plain);
                for s in body {
                    self.write_stmt(s, indent + 1);
                }
                self.continuing_stack.pop();
                writeln!(self.out, "{pad}}}").ok();
            }
            Stmt::While { cond, body, .. } => {
                let c = self.emit_expr(cond);
                writeln!(self.out, "{pad}while ({c}) {{").ok();
                self.continuing_stack.push(HlslLoopFrame::Plain);
                for s in body {
                    self.write_stmt(s, indent + 1);
                }
                self.continuing_stack.pop();
                writeln!(self.out, "{pad}}}").ok();
            }
            Stmt::Loop { body, continuing, .. } => {
                writeln!(self.out, "{pad}while (true) {{").ok();
                if let Some(cont) = continuing {
                    writeln!(self.out, "{pad}    bool _rune_cont = false;").ok();
                    writeln!(self.out, "{pad}    do {{").ok();
                    self.continuing_stack.push(HlslLoopFrame::Continuing);
                    for s in body {
                        self.write_stmt(s, indent + 2);
                    }
                    self.continuing_stack.pop();
                    writeln!(self.out, "{pad}        _rune_cont = true;").ok();
                    writeln!(self.out, "{pad}    }} while (false);").ok();
                    writeln!(self.out, "{pad}    if (!_rune_cont) {{ break; }}").ok();
                    self.continuing_stack.push(HlslLoopFrame::Plain);
                    for s in cont {
                        self.write_stmt(s, indent + 1);
                    }
                    self.continuing_stack.pop();
                } else {
                    self.continuing_stack.push(HlslLoopFrame::Plain);
                    for s in body {
                        self.write_stmt(s, indent + 1);
                    }
                    self.continuing_stack.pop();
                }
                writeln!(self.out, "{pad}}}").ok();
            }
            Stmt::Switch { selector, cases, .. } => {
                let in_cont = matches!(
                    self.continuing_stack.last(),
                    Some(HlslLoopFrame::Continuing | HlslLoopFrame::SwitchInContinuing)
                );
                if in_cont {
                    self.continuing_stack.push(HlslLoopFrame::SwitchInContinuing);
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
                        self.write_stmt(st, indent + 2);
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
                    Some(HlslLoopFrame::Continuing | HlslLoopFrame::SwitchInContinuing)
                ) {
                    writeln!(self.out, "{pad}_rune_cont = true; break;").ok();
                } else {
                    writeln!(self.out, "{pad}continue;").ok();
                }
            }
            Stmt::Discard(_) => { writeln!(self.out, "{pad}discard;").ok(); }
            Stmt::Expr(e) => {
                let s = self.emit_expr(e);
                writeln!(self.out, "{pad}{s};").ok();
            }
        }
    }

    fn inline_simple_stmt(&mut self, stmt: &Stmt) -> String {
        match stmt {
            Stmt::Var { name, ty, init, .. } => {
                let ty_str = ty
                    .as_ref()
                    .map(|t| self.hlsl_type_expr(t))
                    .or_else(|| init.as_ref().map(|e| self.infer_hlsl_expr_type(e)))
                    .unwrap_or_else(|| "uint".to_owned());
                self.local_array_elems.remove(name);
                self.locals.insert(name.clone(), ty_str.clone());
                if let Some(init) = init {
                    format!("{ty_str} {} = {}", hlsl_ident(name), self.emit_expr(init))
                } else {
                    format!("{ty_str} {} = ({ty_str})0", hlsl_ident(name))
                }
            }
            Stmt::Assign { lhs, op, rhs, .. } => {
                if let Some(store) = self.try_emit_raw_storage_store(lhs, *op, rhs) {
                    return store;
                }
                self.emit_assign_expr(lhs, *op, rhs)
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
            Expr::Lit(Literal::Float(v, _)) => format_hlsl_f32(*v),
            Expr::Ident(name) => {
                self.try_emit_raw_storage_ident_load(name).unwrap_or_else(|| hlsl_ident(name))
            }
            Expr::Unary { op, expr } => {
                let op_s = match op {
                    UnOp::Neg => "-",
                    UnOp::Not => "!",
                    UnOp::BitNot => "~",
                    UnOp::AddrOf | UnOp::Deref => "",
                };
                format!("({op_s}{})", self.emit_expr(expr))
            }
            Expr::Binary { op, left, right } => self.emit_binary(*op, left, right),
            Expr::Member { base, field } => {
                if let Some(load) = self.try_emit_raw_storage_place_load(expr) {
                    return load;
                }
                if let Some(mat_read) = self.try_emit_split_mat_member_read(base, field) {
                    return mat_read;
                }
                format!("{}.{}", self.emit_expr(base), hlsl_ident(field))
            }
            Expr::Index { base, index } => {
                if let Some(load) = self.try_emit_raw_storage_place_load(expr) {
                    return load;
                }
                if let Some(mat_elem) = self.try_emit_split_mat_array_read(base, index) {
                    return mat_elem;
                }
                format!("{}[{}]", self.emit_expr(base), self.emit_expr(index))
            }
            Expr::Call { callee, template_args, args } => {
                self.emit_call(callee, template_args, args)
            }
        }
    }

    fn emit_call(&self, callee: &str, template_args: &[TemplateArg], args: &[Expr]) -> String {
        let a: Vec<String> = args.iter().map(|e| self.emit_expr(e)).collect();
        match callee {
            "textureSample" if a.len() >= 3 => format!("{}.Sample({}, {})", a[0], a[1], a[2]),
            "textureSampleLevel" if a.len() >= 4 => {
                format!("{}.SampleLevel({}, {}, {})", a[0], a[1], a[2], a[3])
            }
            "textureLoad" if a.len() >= 3 => {
                format!("{}.Load(int3({}, {}))", a[0], a[1], a[2])
            }
            "textureStore" if a.len() >= 3 => format!("{}[{}] = {}", a[0], a[1], a[2]),
            "textureDimensions" if a.len() >= 2 => {
                format!("_rune_tex_dims_2d_lod({}, (uint)({}))", a[0], a[1])
            }
            "textureDimensions" if !a.is_empty() => format!("_rune_tex_dims_2d({})", a[0]),
            "select" if a.len() == 3 => format!("(({}) ? ({}) : ({}))", a[2], a[1], a[0]),
            "mix" if a.len() == 3 => format!("lerp({}, {}, {})", a[0], a[1], a[2]),
            "fract" if a.len() == 1 => format!("frac({})", a[0]),
            "inverseSqrt" if a.len() == 1 => format!("rsqrt({})", a[0]),
            "sign" if a.len() == 1 => format!("_rune_sign({})", a[0]),
            "dpdx" if a.len() == 1 => format!("ddx({})", a[0]),
            "dpdy" if a.len() == 1 => format!("ddy({})", a[0]),
            "workgroupBarrier" => "GroupMemoryBarrierWithGroupSync()".to_owned(),
            "storageBarrier" => "DeviceMemoryBarrierWithGroupSync()".to_owned(),
            "bitcast" if a.len() == 1 => {
                let target = match template_args.first() {
                    Some(TemplateArg::Type(t)) => self.hlsl_type_expr(t),
                    _ => "float".to_owned(),
                };
                match target.as_str() {
                    "float" | "float2" | "float3" | "float4" => format!("asfloat({})", a[0]),
                    "uint" | "uint2" | "uint3" | "uint4" => format!("asuint({})", a[0]),
                    "int" | "int2" | "int3" | "int4" => format!("asint({})", a[0]),
                    _ => format!("({target})({})", a[0]),
                }
            }
            _ => {
                if self.struct_names.contains(callee) {
                    return format!("_ctor_{callee}({})", a.join(", "));
                }
                if let Some(hlsl_ty) = self.hlsl_ctor_name(callee, template_args) {
                    if self.struct_names.contains(&hlsl_ty) {
                        return format!("_ctor_{hlsl_ty}({})", a.join(", "));
                    }
                    if a.is_empty() && is_hlsl_matrix(&hlsl_ty) {
                        return format!("(({hlsl_ty})0)");
                    }
                    // HLSL SM 5.1 requires a C-style cast for scalar-to-vector splat or scalar cast.
                    if a.len() == 1 {
                        return format!("(({hlsl_ty})({}))", a[0]);
                    }
                    return format!("{hlsl_ty}({})", a.join(", "));
                }
                format!("{callee}({})", a.join(", "))
            }
        }
    }

}
