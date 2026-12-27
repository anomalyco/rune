//! HLSL SM 5.1 semantic and interpolation/invariance modifier formatting for shader I/O.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fmt::Write as _;

use crate::WgslStage;
use crate::ast::{AddressSpace, AttrArg, Attribute, Expr, FnDecl, FnParam, Literal};
use crate::check::{
    EntryPointInfo, EntryPointIo, FieldBinding, FieldLayout, InterpolationSampling,
    InterpolationType, StructLayout, Type, ValidatedModule, is_integer_io_type,
};

use super::bindings::{collect_reachability, collect_stmt_local_names};
use super::helpers::{
    collect_hlsl_buffer_structs, entry_stage, hlsl_ident, hlsl_type_from_resolved,
};
use super::ptr::{collect_io_struct_kinds, resolve_io_struct_name};
use super::{HlslWriter, IoKind};

const SPECIAL_CONSTANTS_CBUFFER: &str = "_RuneSpecialConstants";
const SPECIAL_FIRST_VERTEX: &str = "_rune_first_vertex";
const SPECIAL_FIRST_INSTANCE: &str = "_rune_first_instance";
const SPECIAL_OTHER: &str = "_rune_special_other";

/// Collision-free HLSL identifiers allocated for the synthesized DX12 special-constants cbuffer.
pub(crate) struct SpecialConstantsNames {
    pub(super) cbuffer: String,
    pub(super) first_vertex: String,
    pub(super) first_instance: String,
    pub(super) other: String,
}

fn reserve_ident(used: &mut HashSet<String>, name: &str) {
    used.insert(name.to_owned());
    used.insert(hlsl_ident(name));
}

fn alloc_fresh_ident(used: &mut HashSet<String>, base: &str) -> String {
    if used.insert(base.to_owned()) {
        return base.to_owned();
    }
    let mut n = 1usize;
    loop {
        let candidate = format!("{base}_{n}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        n += 1;
    }
}

impl SpecialConstantsNames {
    /// Allocates cbuffer and member names absent from every raw and `hlsl_ident`-escaped
    /// identifier in `module` (globals, consts, overrides, aliases, structs, struct fields,
    /// entry points, helper functions, parameters, and locals).
    pub(super) fn allocate(module: &ValidatedModule) -> Self {
        let mut used = HashSet::new();
        for g in module.globals() {
            reserve_ident(&mut used, &g.name);
        }
        for g in &module.ast.globals {
            reserve_ident(&mut used, &g.name);
        }
        for c in &module.ast.consts {
            reserve_ident(&mut used, &c.name);
        }
        for o in &module.ast.overrides {
            reserve_ident(&mut used, &o.name);
        }
        for a in &module.ast.aliases {
            reserve_ident(&mut used, &a.name);
        }
        for s in &module.ast.structs {
            reserve_ident(&mut used, &s.name);
            for field in &s.fields {
                reserve_ident(&mut used, &field.name);
            }
        }
        for f in &module.ast.functions {
            reserve_ident(&mut used, &f.name);
            for param in &f.params {
                reserve_ident(&mut used, &param.name);
            }
            collect_stmt_local_names(&f.body, &mut used);
        }
        Self {
            cbuffer: alloc_fresh_ident(&mut used, SPECIAL_CONSTANTS_CBUFFER),
            first_vertex: alloc_fresh_ident(&mut used, SPECIAL_FIRST_VERTEX),
            first_instance: alloc_fresh_ident(&mut used, SPECIAL_FIRST_INSTANCE),
            other: alloc_fresh_ident(&mut used, SPECIAL_OTHER),
        }
    }
}

#[derive(Clone, Copy)]
enum VertexOffsetKind {
    FirstVertex,
    FirstInstance,
}

fn vertex_offset_kind(builtin: &str) -> Option<VertexOffsetKind> {
    match builtin {
        "vertex_index" => Some(VertexOffsetKind::FirstVertex),
        "instance_index" => Some(VertexOffsetKind::FirstInstance),
        _ => None,
    }
}

fn builtin_name<'a>(binding: Option<&'a FieldBinding>, attrs: &'a [Attribute]) -> Option<&'a str> {
    if let Some(binding) = binding {
        return match binding {
            FieldBinding::Builtin(name) => Some(name.as_str()),
            FieldBinding::Location { .. } => None,
        };
    }
    attrs.iter().find_map(|a| {
        if a.name == "builtin"
            && let Some(AttrArg::Ident(name) | AttrArg::Expr(Expr::Ident(name))) = a.args.first()
        {
            Some(name.as_str())
        } else {
            None
        }
    })
}

fn for_each_param_builtin<'a>(
    module: &'a ValidatedModule,
    io: Option<&'a EntryPointIo>,
    param: &'a FnParam,
    mut visit: impl FnMut(Option<&'a str>, &'a str),
) {
    let binding = io.and_then(|entry| entry.binding.as_ref());
    if let Some(name) = builtin_name(binding, &param.attrs) {
        visit(None, name);
        return;
    }
    let struct_name = match io.map(|entry| &entry.ty) {
        Some(Type::Struct(name)) => Some(name.as_str()),
        _ => resolve_io_struct_name(module, &param.ty),
    };
    let Some(struct_name) = struct_name else { return };
    if let Some(layout) = module.struct_layout(struct_name) {
        for field in &layout.fields {
            if let Some(FieldBinding::Builtin(b)) = &field.binding {
                visit(Some(&field.name), b);
            }
        }
    } else if let Some(decl) = module.ast.structs.iter().find(|s| s.name == struct_name) {
        for field in &decl.fields {
            if let Some(b) = builtin_name(None, &field.attrs) {
                visit(Some(&field.name), b);
            }
        }
    }
}

/// Returns `true` when any emitted vertex entry point reads `@builtin(vertex_index)` or
/// `@builtin(instance_index)` directly or via an input struct field.
pub(super) fn needs_vertex_special_constants(
    module: &ValidatedModule,
    entry_point: Option<&str>,
) -> bool {
    let mut needed = false;
    for f in &module.ast.functions {
        if entry_point.is_some_and(|n| n != f.name)
            || entry_stage(&f.attrs) != Some(WgslStage::Vertex)
        {
            continue;
        }
        let ep = module.entry_point(&f.name);
        for (idx, param) in f.params.iter().enumerate() {
            for_each_param_builtin(
                module,
                ep.and_then(|e| e.inputs.get(idx)),
                param,
                |_, b| {
                    if vertex_offset_kind(b).is_some() {
                        needed = true;
                    }
                },
            );
            if needed {
                return true;
            }
        }
    }
    false
}

impl HlslWriter<'_> {
    /// Emits WGSL-to-HLSL entry-point built-in adjustments after `param_prologue`:
    ///
    /// - Vertex `SV_VertexID` / `SV_InstanceID`: adds `_rune_first_vertex` / `_rune_first_instance`
    ///   when `special_constants_register` is set (D3D12 omits draw offsets from both semantics).
    /// - Fragment `SV_Position`: replaces `.w` with `1.0 / .w` because D3D12 supplies clip-space
    ///   `w`, whereas WGSL defines fragment `@builtin(position).w` as the interpolated reciprocal
    ///   `1.0 / vertex_w` (matching Metal `[[position]].w` and Vulkan `FragCoord.w`, as in
    ///   `gfx-rs/wgpu#4963`).
    pub(super) fn emit_entry_builtin_prologues(
        &mut self,
        stage: Option<WgslStage>,
        ep: Option<&EntryPointInfo>,
        params: &[FnParam],
    ) {
        let Some(stage @ (WgslStage::Vertex | WgslStage::Fragment)) = stage else { return };
        if stage == WgslStage::Vertex && self.special_constants.is_none() {
            return;
        }
        for (idx, param) in params.iter().enumerate() {
            let pname = self.emit_local_ident(&param.name);
            let out = &mut self.out;
            let special = self.special_constants.as_ref();
            for_each_param_builtin(
                self.module,
                ep.and_then(|e| e.inputs.get(idx)),
                param,
                |field, b| match stage {
                    WgslStage::Vertex => {
                        let (Some(names), Some(kind)) = (special, vertex_offset_kind(b)) else {
                            return;
                        };
                        let member = match kind {
                            VertexOffsetKind::FirstVertex => &names.first_vertex,
                            VertexOffsetKind::FirstInstance => &names.first_instance,
                        };
                        match field {
                            Some(f) => {
                                writeln!(out, "    {pname}.{} += {member};", hlsl_ident(f)).ok();
                            }
                            None => {
                                writeln!(out, "    {pname} += {member};").ok();
                            }
                        }
                    }
                    WgslStage::Fragment if b == "position" => match field {
                        Some(f) => {
                            let fname = hlsl_ident(f);
                            writeln!(out, "    {pname}.{fname}.w = 1.0 / {pname}.{fname}.w;").ok();
                        }
                        None => {
                            writeln!(out, "    {pname}.w = 1.0 / {pname}.w;").ok();
                        }
                    },
                    _ => {}
                },
            );
        }
    }
}

/// Canonical HLSL inter-stage declaration order: `SV_Position` first, then `@location(N)` in
/// ascending order, then other (system-generated) built-ins in stable declaration order.
///
/// D3D12 links vertex `OSGN` and pixel `ISGN` signatures by FXC-assigned register order, which
/// follows declaration order. Keeping `SV_Position` first preserves position-only standalone
/// fragment shaders and existing `rune-wgsl` conventions.
pub(super) fn inter_stage_order(binding: Option<&FieldBinding>) -> (u8, u32) {
    match binding {
        Some(FieldBinding::Builtin(name)) if name == "position" => (0, 0),
        Some(FieldBinding::Location { location, .. }) => (1, *location),
        Some(FieldBinding::Builtin(_)) => (2, 0),
        None => (3, 0),
    }
}

fn attr_binding(attrs: &[Attribute]) -> Option<FieldBinding> {
    for a in attrs {
        if a.name == "location"
            && let Some(AttrArg::Expr(Expr::Lit(Literal::Int(loc, _)))) = a.args.first()
        {
            return Some(FieldBinding::Location { location: *loc as u32, blend_src: None });
        }
        if a.name == "builtin"
            && let Some(AttrArg::Ident(name) | AttrArg::Expr(Expr::Ident(name))) = a.args.first()
        {
            return Some(FieldBinding::Builtin(name.clone()));
        }
    }
    None
}

fn same_inter_stage_binding(a: Option<&FieldBinding>, b: Option<&FieldBinding>) -> bool {
    match (a, b) {
        (
            Some(FieldBinding::Location { location: la, .. }),
            Some(FieldBinding::Location { location: lb, .. }),
        ) => la == lb,
        (Some(FieldBinding::Builtin(ba)), Some(FieldBinding::Builtin(bb))) => ba == bb,
        _ => false,
    }
}

/// Returns struct field indices in HLSL emission order.
///
/// Inter-stage structs are ordered by [`inter_stage_order`] so vertex outputs and fragment
/// inputs assign matching DXBC registers; buffer, vertex-input, fragment-output, and plain
/// structs keep their WGSL declaration order.
pub(super) fn ordered_struct_field_indices(
    field_count: usize,
    is_buf: bool,
    io_kind: Option<IoKind>,
    layout: Option<&StructLayout>,
) -> Vec<usize> {
    let mut order: Vec<usize> = (0..field_count).collect();
    if !is_buf
        && io_kind == Some(IoKind::InterStage)
        && let Some(sl) = layout
        && sl.fields.len() == field_count
    {
        order.sort_by_key(|&idx| inter_stage_order(sl.fields[idx].binding.as_ref()));
    }
    order
}

/// Returns a vertex entry point's inter-stage outputs in the exact order `emit_hlsl` emits them
/// when compiling `entry_point` alone (matching FXC's `OSGN` declaration order).
///
/// Pass the returned vector in [`super::HlslOptions::vertex_outputs`] when compiling a paired
/// fragment entry point so subset and sparse fragment inputs pack into identical DXBC registers.
/// Returns `None` if `entry_point` is missing, is not a vertex entry point, or has no output.
pub fn vertex_output_signature(
    module: &ValidatedModule,
    entry_point: &str,
) -> Option<Vec<EntryPointIo>> {
    let ep = module.entry_point(entry_point)?;
    if ep.stage != WgslStage::Vertex {
        return None;
    }
    let out = ep.output.as_ref()?;
    if let Type::Struct(sn) = &out.ty {
        let io_kinds = collect_io_struct_kinds(module, Some(entry_point));
        let reachable = collect_reachability(module, Some(entry_point));
        let mut buffer_structs = HashSet::new();
        for g in module.globals() {
            if matches!(g.space, AddressSpace::Uniform | AddressSpace::Immediate)
                && reachable.includes_global(&g.name)
            {
                collect_hlsl_buffer_structs(&g.ty, module, &mut buffer_structs);
            }
        }
        let is_buf = buffer_structs.contains(sn);
        let layout = module.struct_layout_for(sn, is_buf)?;
        let order = ordered_struct_field_indices(
            layout.fields.len(),
            is_buf,
            io_kinds.get(sn).copied(),
            Some(layout),
        );
        let mut sig = Vec::with_capacity(order.len());
        for idx in order {
            let fl = &layout.fields[idx];
            if fl.binding.is_none() {
                continue;
            }
            sig.push(EntryPointIo {
                name: Some(fl.name.clone()),
                ty: fl.ty.clone(),
                binding: fl.binding.clone(),
                interpolation: fl.interpolation,
                sampling: fl.sampling,
                invariant: fl.invariant,
            });
        }
        Some(sig)
    } else if out.binding.is_some() {
        Some(vec![out.clone()])
    } else {
        None
    }
}

struct BoundParam {
    idx: usize,
    pname: String,
    ptr_mod: &'static str,
    base_ty: String,
    dims: String,
}

struct FlatFsInput {
    binding: Option<FieldBinding>,
    key: (u8, u32),
    decl: String,
}

impl HlslWriter<'_> {
    fn write_bound_params(
        &mut self,
        f: &FnDecl,
        stage: Option<WgslStage>,
        ep: Option<&EntryPointInfo>,
        bound: &[BoundParam],
        order: impl IntoIterator<Item = usize>,
    ) {
        for (pos, i) in order.into_iter().enumerate() {
            if pos > 0 {
                self.out.push_str(", ");
            }
            let bp = &bound[i];
            let p = &f.params[bp.idx];
            let (mods, sem) = if let Some(st) = stage {
                hlsl_param_io(ep.and_then(|e| e.inputs.get(bp.idx)), &p.attrs, st)
            } else {
                ("", String::new())
            };
            write!(
                self.out,
                "{mods}{}{} {}{}{sem}",
                bp.ptr_mod, bp.base_ty, bp.pname, bp.dims
            )
            .ok();
        }
    }

    fn flatten_fs_inputs(
        &mut self,
        f: &FnDecl,
        ep: Option<&EntryPointInfo>,
        bound: &[BoundParam],
        struct_params: &[Option<&str>],
        param_bindings: &[Vec<Option<FieldBinding>>],
    ) -> (Vec<FlatFsInput>, Vec<String>) {
        let module = self.module;
        let mut flat = Vec::new();
        let mut prologue = Vec::new();
        for (i, bp) in bound.iter().enumerate() {
            let p = &f.params[bp.idx];
            if let Some(sn) = struct_params[i]
                && let Some(sl) = module.struct_layout_for(sn, self.buffer_structs.contains(sn))
            {
                let decl = module.ast.structs.iter().find(|s| s.name == sn);
                prologue.push(format!("{} {} = ({})0;", bp.base_ty, bp.pname, bp.base_ty));
                for (fidx, fl) in sl.fields.iter().enumerate() {
                    if fl.binding.is_none() {
                        continue;
                    }
                    let key = inter_stage_order(fl.binding.as_ref());
                    let f_ty = decl
                        .and_then(|d| d.fields.get(fidx))
                        .map(|df| self.hlsl_type_expr(&df.ty))
                        .unwrap_or_else(|| hlsl_type_from_resolved(&fl.ty));
                    let (mods, sem) = hlsl_field_io(fl, Some(IoKind::InterStage));
                    let tmp = self.alloc_temp("_rune_in");
                    self.reserve_name(tmp.clone());
                    flat.push(FlatFsInput {
                        binding: fl.binding.clone(),
                        key,
                        decl: format!("{mods}{f_ty} {tmp}{sem}"),
                    });
                    prologue.push(format!("{}.{} = {tmp};", bp.pname, hlsl_ident(&fl.name)));
                }
            } else {
                let binding = param_bindings[i].first().cloned().flatten();
                let key = inter_stage_order(binding.as_ref());
                let (mods, sem) = hlsl_param_io(
                    ep.and_then(|e| e.inputs.get(bp.idx)),
                    &p.attrs,
                    WgslStage::Fragment,
                );
                flat.push(FlatFsInput {
                    binding,
                    key,
                    decl: format!(
                        "{mods}{}{} {}{}{sem}",
                        bp.ptr_mod, bp.base_ty, bp.pname, bp.dims
                    ),
                });
            }
        }
        (flat, prologue)
    }

    /// Emits function parameters, binds parameter locals/renames, and returns any prologue
    /// statements needed to reconstruct flattened fragment input structs.
    pub(super) fn emit_fn_params(
        &mut self,
        f: &FnDecl,
        stage: Option<WgslStage>,
        ep: Option<&EntryPointInfo>,
    ) -> Vec<String> {
        let mut bound = Vec::with_capacity(f.params.len());
        for (idx, p) in f.params.iter().enumerate() {
            let (ptr_mod, base_ty, dims, arr_elem, is_ptr) =
                if let Some((q, b, d, e)) = self.resolve_hlsl_ptr_param(&p.ty) {
                    (q, b, d, e, true)
                } else if let Some((b, d, e)) = self.resolve_hlsl_type_array_dims(&p.ty) {
                    ("", b, d, Some(e), false)
                } else {
                    ("", self.hlsl_type_expr(&p.ty), String::new(), None, false)
                };
            let pname = self.alloc_local_ident(&p.name);
            self.bind_local(&p.name, arr_elem.is_none().then(|| base_ty.clone()), arr_elem);
            if is_ptr {
                self.bind_ptr_param(&p.name, pname.clone());
            }
            bound.push(BoundParam { idx, pname, ptr_mod, base_ty, dims });
        }

        if stage != Some(WgslStage::Fragment) || bound.is_empty() {
            self.write_bound_params(f, stage, ep, &bound, 0..bound.len());
            return Vec::new();
        }

        let module = self.module;
        let opts = self.opts;
        let mut param_bindings: Vec<Vec<Option<FieldBinding>>> = Vec::with_capacity(bound.len());
        let mut struct_params: Vec<Option<&str>> = Vec::with_capacity(bound.len());
        for bp in &bound {
            let p = &f.params[bp.idx];
            if let Some(sn) = resolve_io_struct_name(module, &p.ty)
                && let Some(sl) = module.struct_layout_for(sn, self.buffer_structs.contains(sn))
            {
                let order = ordered_struct_field_indices(
                    sl.fields.len(),
                    self.buffer_structs.contains(sn),
                    self.io_struct_kinds.get(sn).copied(),
                    Some(sl),
                );
                let bindings = order.into_iter().map(|i| sl.fields[i].binding.clone()).collect();
                param_bindings.push(bindings);
                struct_params.push(Some(sn));
            } else {
                let binding = ep
                    .and_then(|e| e.inputs.get(bp.idx))
                    .and_then(|i| i.binding.clone())
                    .or_else(|| attr_binding(&p.attrs));
                param_bindings.push(vec![binding]);
                struct_params.push(None);
            }
        }

        // When paired with a vertex output signature, mirror its exact declaration order and
        // insert unused placeholder parameters for unread varyings so FXC assigns identical
        // `ISGN` registers and component masks (including packed sub-vec4 varyings), then append
        // fragment-only system-generated built-ins (e.g. `SV_IsFrontFace`) afterward.
        if let Some(vs_outs) = opts.vertex_outputs.as_deref() {
            let active_vs: Vec<&EntryPointIo> = vs_outs
                .iter()
                .filter(|vo| {
                    vo.binding.as_ref().is_some_and(|b| {
                        !hlsl_field_semantic(b, Some(IoKind::InterStage)).is_empty()
                    })
                })
                .collect();
            let flat_existing: Vec<Option<&FieldBinding>> =
                param_bindings.iter().flatten().map(Option::as_ref).collect();
            let exact_prefix = flat_existing.len() >= active_vs.len()
                && active_vs.iter().enumerate().all(|(i, vo)| {
                    same_inter_stage_binding(flat_existing[i], vo.binding.as_ref())
                })
                && flat_existing[active_vs.len()..]
                    .iter()
                    .all(|b| inter_stage_order(*b).0 == 2);
            if exact_prefix {
                self.write_bound_params(f, Some(WgslStage::Fragment), ep, &bound, 0..bound.len());
                return Vec::new();
            }

            let (flat_inputs, prologue) =
                self.flatten_fs_inputs(f, ep, &bound, &struct_params, &param_bindings);
            let mut consumed = vec![false; flat_inputs.len()];
            let mut emitted = Vec::with_capacity(active_vs.len() + flat_inputs.len());
            for vo in active_vs {
                if let Some(pos) = flat_inputs.iter().enumerate().position(|(i, item)| {
                    !consumed[i]
                        && same_inter_stage_binding(item.binding.as_ref(), vo.binding.as_ref())
                }) {
                    consumed[pos] = true;
                    emitted.push(flat_inputs[pos].decl.clone());
                } else if let Some(binding) = vo.binding.as_ref() {
                    let mods = hlsl_io_modifier(
                        binding,
                        &vo.ty,
                        Some(IoKind::InterStage),
                        vo.interpolation,
                        vo.sampling,
                        false,
                    );
                    let sem = hlsl_field_semantic(binding, Some(IoKind::InterStage));
                    let ty = hlsl_type_from_resolved(&vo.ty);
                    let tmp = self.alloc_temp("_rune_unused");
                    self.reserve_name(tmp.clone());
                    emitted.push(format!("{mods}{ty} {tmp}{sem}"));
                }
            }
            let mut remaining: Vec<FlatFsInput> = flat_inputs
                .into_iter()
                .enumerate()
                .filter_map(|(i, item)| (!consumed[i]).then_some(item))
                .collect();
            remaining.sort_by_key(|item| item.key);
            for item in remaining {
                emitted.push(item.decl);
            }
            for (pos, decl) in emitted.iter().enumerate() {
                if pos > 0 {
                    self.out.push_str(", ");
                }
                self.out.push_str(decl);
            }
            return prologue;
        }

        // Standalone emission (no paired vertex signature): sort into canonical inter-stage order,
        // keeping whole parameters intact whenever their emitted keys stay monotonic.
        let param_keys: Vec<Vec<(u8, u32)>> = param_bindings
            .iter()
            .map(|bs| bs.iter().map(|b| inter_stage_order(b.as_ref())).collect())
            .collect();
        let mut param_order: Vec<usize> = (0..bound.len()).collect();
        param_order.sort_by_key(|&i| {
            let ks = &param_keys[i];
            (ks.first().copied().unwrap_or((3, 0)), ks.last().copied().unwrap_or((3, 0)))
        });

        let mut whole_order_valid = true;
        let mut prev_key: Option<(u8, u32)> = None;
        for &i in &param_order {
            for &k in &param_keys[i] {
                if prev_key.is_some_and(|prev| k < prev) {
                    whole_order_valid = false;
                    break;
                }
                prev_key = Some(k);
            }
            if !whole_order_valid {
                break;
            }
        }
        if whole_order_valid {
            self.write_bound_params(f, Some(WgslStage::Fragment), ep, &bound, param_order);
            return Vec::new();
        }

        let (mut flat_inputs, prologue) =
            self.flatten_fs_inputs(f, ep, &bound, &struct_params, &param_bindings);
        flat_inputs.sort_by_key(|item| item.key);
        for (pos, item) in flat_inputs.iter().enumerate() {
            if pos > 0 {
                self.out.push_str(", ");
            }
            self.out.push_str(&item.decl);
        }
        prologue
    }
}

fn is_inter_stage_location(binding: &FieldBinding, io_kind: Option<IoKind>) -> bool {
    matches!(binding, FieldBinding::Location { blend_src: None, .. })
        && matches!(io_kind, Some(IoKind::InterStage) | None)
}

/// Formats the leading HLSL SM 5.1 modifier prefix (including a trailing space when non-empty)
/// for a shader I/O field, entry-point parameter, or entry-point return value.
///
/// - `@invariant` (`@builtin(position)`) emits `precise `.
/// - Inter-stage `TEXCOORD{N}` varyings emit `nointerpolation ` for `Flat` and automatically for
///   integer scalar/vector types (`i32`/`u32`) to avoid FXC `error X4576`.
/// - `Linear` emits `noperspective` (plus `centroid` or `sample` when requested).
/// - `Perspective` omits the default prefix for `None`/`Center` and emits `linear centroid ` or
///   `linear sample ` when a non-default sampling mode is requested (required by strict FXC).
/// - Vertex inputs (`LOC{N}`) and fragment outputs (`SV_Target{N}`) receive no interpolation
///   modifier.
pub(super) fn hlsl_io_modifier(
    binding: &FieldBinding,
    ty: &Type,
    io_kind: Option<IoKind>,
    interpolation: Option<InterpolationType>,
    sampling: Option<InterpolationSampling>,
    invariant: bool,
) -> &'static str {
    if invariant {
        return "precise ";
    }
    if !is_inter_stage_location(binding, io_kind) {
        return "";
    }
    match (interpolation, sampling) {
        (Some(InterpolationType::Flat), _) => "nointerpolation ",
        (None, _) if is_integer_io_type(ty) => "nointerpolation ",
        (Some(InterpolationType::Linear), Some(InterpolationSampling::Centroid)) => {
            "noperspective centroid "
        }
        (Some(InterpolationType::Linear), Some(InterpolationSampling::Sample)) => {
            "noperspective sample "
        }
        (Some(InterpolationType::Linear), _) => "noperspective ",
        (Some(InterpolationType::Perspective), Some(InterpolationSampling::Centroid)) => {
            "linear centroid "
        }
        (Some(InterpolationType::Perspective), Some(InterpolationSampling::Sample)) => {
            "linear sample "
        }
        (Some(InterpolationType::Perspective), _) | (None, _) => "",
    }
}

/// Formats the trailing HLSL semantic (` : SV_Position`, ` : TEXCOORD{N}`, ` : LOC{N}`,
/// ` : SV_Target{N}`) for `binding` under `io_kind`.
pub(super) fn hlsl_field_semantic(binding: &FieldBinding, io_kind: Option<IoKind>) -> String {
    match binding {
        FieldBinding::Builtin(b) => match b.as_str() {
            "position" => " : SV_Position".to_owned(),
            "vertex_index" => " : SV_VertexID".to_owned(),
            "instance_index" => " : SV_InstanceID".to_owned(),
            "front_facing" => " : SV_IsFrontFace".to_owned(),
            "frag_depth" => " : SV_Depth".to_owned(),
            "sample_index" => " : SV_SampleIndex".to_owned(),
            "sample_mask" => " : SV_Coverage".to_owned(),
            "global_invocation_id" => " : SV_DispatchThreadID".to_owned(),
            "local_invocation_id" => " : SV_GroupThreadID".to_owned(),
            "workgroup_id" => " : SV_GroupID".to_owned(),
            "local_invocation_index" => " : SV_GroupIndex".to_owned(),
            // `num_workgroups` has no HLSL SM 5.1 semantic; all other unsupported `@builtin`
            // names are rejected during `check::validate_module`.
            _ => String::new(),
        },
        FieldBinding::Location { location, blend_src } => match (io_kind, blend_src) {
            (_, Some(src)) => format!(" : SV_Target{src}"),
            (Some(IoKind::FragmentOutput), None) => format!(" : SV_Target{location}"),
            (Some(IoKind::VertexInput), None) => format!(" : LOC{location}"),
            _ => format!(" : TEXCOORD{location}"),
        },
    }
}

/// Returns `(modifier_prefix, semantic_suffix)` for a struct field layout.
pub(super) fn hlsl_field_io(field: &FieldLayout, io_kind: Option<IoKind>) -> (&'static str, String) {
    let Some(binding) = field.binding.as_ref() else {
        return ("", String::new());
    };
    let mods = hlsl_io_modifier(
        binding,
        &field.ty,
        io_kind,
        field.interpolation,
        field.sampling,
        field.invariant,
    );
    (mods, hlsl_field_semantic(binding, io_kind))
}

fn hlsl_entry_io(io: &EntryPointIo, io_kind: IoKind) -> (&'static str, String) {
    let Some(binding) = io.binding.as_ref() else {
        return ("", String::new());
    };
    let kind = Some(io_kind);
    let mods = hlsl_io_modifier(binding, &io.ty, kind, io.interpolation, io.sampling, io.invariant);
    (mods, hlsl_field_semantic(binding, kind))
}

fn hlsl_attr_semantic(attrs: &[Attribute], location_kind: IoKind) -> String {
    for a in attrs {
        if a.name == "builtin"
            && let Some(AttrArg::Ident(b)) = a.args.first()
        {
            return hlsl_field_semantic(&FieldBinding::Builtin(b.clone()), None);
        }
        if a.name == "location"
            && let Some(AttrArg::Expr(Expr::Lit(Literal::Int(loc, _)))) = a.args.first()
        {
            return hlsl_field_semantic(
                &FieldBinding::Location { location: *loc as u32, blend_src: None },
                Some(location_kind),
            );
        }
    }
    String::new()
}

/// Returns `(modifier_prefix, semantic_suffix)` for a standalone entry-point parameter.
pub(super) fn hlsl_param_io(
    io: Option<&EntryPointIo>,
    attrs: &[Attribute],
    stage: WgslStage,
) -> (&'static str, String) {
    let kind = if stage == WgslStage::Vertex { IoKind::VertexInput } else { IoKind::InterStage };
    match io {
        Some(entry) => hlsl_entry_io(entry, kind),
        None => ("", hlsl_attr_semantic(attrs, kind)),
    }
}

/// Returns `(modifier_prefix, semantic_suffix)` for a standalone entry-point return value.
pub(super) fn hlsl_return_io(
    io: Option<&EntryPointIo>,
    attrs: &[Attribute],
    stage: WgslStage,
) -> (&'static str, String) {
    let kind =
        if stage == WgslStage::Fragment { IoKind::FragmentOutput } else { IoKind::InterStage };
    match io {
        Some(entry) => hlsl_entry_io(entry, kind),
        None => ("", hlsl_attr_semantic(attrs, kind)),
    }
}
