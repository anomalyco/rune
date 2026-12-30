//! Zero-dependency `#![forbid(unsafe_code)]` WGSL -> SPIR-V 1.3 binary emitter matching
//! `crates/rune-gpu/src/vulkan/descriptors.rs` (`DescriptorSet = group`, `Binding = binding`,
//! `PushConstant` block for `var<immediate>`).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet};

use super::ast::*;
use super::check::{Scalar, Type, ValidatedModule, round_up};
use super::{WgslError, WgslStage};

mod binding_array;
mod calls;
mod f16;
mod fn_emit;
mod image;
mod layout;
mod matrix;
mod ptr_wg;
pub(crate) mod subgroup;
mod texture;
pub(crate) use fn_emit::{emit_io_var, field_binding_is_flat};
use image::{PrivConstCtx, reject_runtime_array, validate_storage_runtime_array};
pub(crate) use image::resolve_ast_type;
pub(crate) use layout::{push_inst, push_inst_parts, push_inst_repeat, push_inst_str};
pub(crate) use texture::{HandleFlags, ast_handle_flags, spv_sampled_scalar};
use texture::storage_format_info;
#[cfg(test)]
pub(crate) use matrix::{
    DEC_COL_MAJOR, DEC_MATRIX_STRIDE, GLSL_DETERMINANT, OP_MATRIX_TIMES_MATRIX,
    OP_MATRIX_TIMES_SCALAR, OP_MATRIX_TIMES_VECTOR, OP_TRANSPOSE, OP_VECTOR_TIMES_MATRIX,
};
#[cfg(test)]
mod builtins_tests;
#[cfg(test)]
mod entry_point_tests;
#[cfg(test)]
mod f16_tests;
#[cfg(test)]
mod soundness_tests;
#[cfg(test)]
#[path = "spv_stream_fast_tests.rs"]
mod spv_stream_fast_tests;
#[cfg(test)]
mod texture_ext_tests;
#[cfg(test)]
mod texture_tests;
#[cfg(test)]
mod workgroup_ptr_tests;
use fn_emit as expr;

pub(crate) const SPIRV_MAGIC: u32 = 0x0723_0203;
pub(crate) const SPIRV_VERSION_1_3: u32 = 0x0001_0300;

// SPIR-V opcodes
pub(crate) const OP_EXT_INST_IMPORT: u16 = 11;
pub(crate) const OP_EXT_INST: u16 = 12;
pub(crate) const OP_MEMORY_MODEL: u16 = 14;
pub(crate) const OP_ENTRY_POINT: u16 = 15;
pub(crate) const OP_EXECUTION_MODE: u16 = 16;
pub(crate) const OP_CAPABILITY: u16 = 17;
pub(crate) const OP_TYPE_VOID: u16 = 19;
pub(crate) const OP_TYPE_BOOL: u16 = 20;
pub(crate) const OP_TYPE_INT: u16 = 21;
pub(crate) const OP_TYPE_FLOAT: u16 = 22;
pub(crate) const OP_TYPE_VECTOR: u16 = 23;
pub(crate) const OP_TYPE_MATRIX: u16 = 24;
pub(crate) const OP_TYPE_IMAGE: u16 = 25;
pub(crate) const OP_TYPE_SAMPLER: u16 = 26;
pub(crate) const OP_TYPE_SAMPLED_IMAGE: u16 = 27;
pub(crate) const OP_TYPE_ARRAY: u16 = 28;
pub(crate) const OP_TYPE_RUNTIME_ARRAY: u16 = 29;
pub(crate) const OP_TYPE_STRUCT: u16 = 30;
pub(crate) const OP_TYPE_POINTER: u16 = 32;
pub(crate) const OP_TYPE_FUNCTION: u16 = 33;
pub(crate) const OP_CONSTANT_TRUE: u16 = 41;
pub(crate) const OP_CONSTANT_FALSE: u16 = 42;
pub(crate) const OP_CONSTANT: u16 = 43;
pub(crate) const OP_CONSTANT_COMPOSITE: u16 = 44;
pub(crate) const OP_FUNCTION: u16 = 54;
pub(crate) const OP_FUNCTION_PARAMETER: u16 = 55;
pub(crate) const OP_FUNCTION_END: u16 = 56;
pub(crate) const OP_FUNCTION_CALL: u16 = 57;
pub(crate) const OP_VARIABLE: u16 = 59;
pub(crate) const OP_LOAD: u16 = 61;
pub(crate) const OP_STORE: u16 = 62;
pub(crate) const OP_ACCESS_CHAIN: u16 = 65;
pub(crate) const OP_DECORATE: u16 = 71;
pub(crate) const OP_MEMBER_DECORATE: u16 = 72;
pub(crate) const OP_VECTOR_SHUFFLE: u16 = 79;
pub(crate) const OP_COMPOSITE_CONSTRUCT: u16 = 80;
pub(crate) const OP_COMPOSITE_EXTRACT: u16 = 81;
pub(crate) const OP_SAMPLED_IMAGE: u16 = 86;
pub(crate) const OP_IMAGE_SAMPLE_IMPLICIT_LOD: u16 = 87;
pub(crate) const OP_IMAGE_SAMPLE_EXPLICIT_LOD: u16 = 88;
pub(crate) const OP_IMAGE_FETCH: u16 = 95;
pub(crate) const OP_IMAGE_READ: u16 = 98;
pub(crate) const OP_IMAGE_WRITE: u16 = 99;
pub(crate) const OP_IMAGE_QUERY_SIZE_LOD: u16 = 103;
pub(crate) const OP_IMAGE_QUERY_SIZE: u16 = 104;
pub(crate) const OP_IMAGE_QUERY_SAMPLES: u16 = 107;
pub(crate) const OP_CONVERT_F_TO_U: u16 = 109;
pub(crate) const OP_CONVERT_F_TO_S: u16 = 110;
pub(crate) const OP_CONVERT_S_TO_F: u16 = 111;
pub(crate) const OP_CONVERT_U_TO_F: u16 = 112;
pub(crate) const OP_BITCAST: u16 = 124;
pub(crate) const OP_S_NEGATE: u16 = 126;
pub(crate) const OP_F_NEGATE: u16 = 127;
pub(crate) const OP_I_ADD: u16 = 128;
pub(crate) const OP_F_ADD: u16 = 129;
pub(crate) const OP_I_SUB: u16 = 130;
pub(crate) const OP_F_SUB: u16 = 131;
pub(crate) const OP_I_MUL: u16 = 132;
pub(crate) const OP_F_MUL: u16 = 133;
pub(crate) const OP_U_DIV: u16 = 134;
pub(crate) const OP_S_DIV: u16 = 135;
pub(crate) const OP_F_DIV: u16 = 136;
pub(crate) const OP_U_MOD: u16 = 137;
pub(crate) const OP_S_REM: u16 = 138;
pub(crate) const OP_F_REM: u16 = 140;
pub(crate) const OP_DOT: u16 = 148;
pub(crate) const OP_ANY: u16 = 154;
pub(crate) const OP_ALL: u16 = 155;
pub(crate) const OP_LOGICAL_OR: u16 = 166;
pub(crate) const OP_LOGICAL_AND: u16 = 167;
pub(crate) const OP_LOGICAL_NOT: u16 = 168;
pub(crate) const OP_SELECT: u16 = 169;
pub(crate) const OP_I_EQUAL: u16 = 170;
pub(crate) const OP_I_NOT_EQUAL: u16 = 171;
pub(crate) const OP_U_GREATER_THAN: u16 = 172;
pub(crate) const OP_S_GREATER_THAN: u16 = 173;
pub(crate) const OP_U_GREATER_THAN_EQUAL: u16 = 174;
pub(crate) const OP_S_GREATER_THAN_EQUAL: u16 = 175;
pub(crate) const OP_U_LESS_THAN: u16 = 176;
pub(crate) const OP_S_LESS_THAN: u16 = 177;
pub(crate) const OP_U_LESS_THAN_EQUAL: u16 = 178;
pub(crate) const OP_S_LESS_THAN_EQUAL: u16 = 179;
pub(crate) const OP_F_ORD_EQUAL: u16 = 180;
pub(crate) const OP_F_UNORD_NOT_EQUAL: u16 = 183;
pub(crate) const OP_F_ORD_LESS_THAN: u16 = 184;
pub(crate) const OP_F_ORD_GREATER_THAN: u16 = 186;
pub(crate) const OP_F_ORD_LESS_THAN_EQUAL: u16 = 188;
pub(crate) const OP_F_ORD_GREATER_THAN_EQUAL: u16 = 190;
pub(crate) const OP_SHIFT_RIGHT_LOGICAL: u16 = 194;
pub(crate) const OP_SHIFT_RIGHT_ARITHMETIC: u16 = 195;
pub(crate) const OP_SHIFT_LEFT_LOGICAL: u16 = 196;
pub(crate) const OP_BITWISE_OR: u16 = 197;
pub(crate) const OP_BITWISE_XOR: u16 = 198;
pub(crate) const OP_BITWISE_AND: u16 = 199;
pub(crate) const OP_NOT: u16 = 200;
pub(crate) const OP_LOOP_MERGE: u16 = 246;
pub(crate) const OP_SELECTION_MERGE: u16 = 247;
pub(crate) const OP_LABEL: u16 = 248;
pub(crate) const OP_BRANCH: u16 = 249;
pub(crate) const OP_BRANCH_CONDITIONAL: u16 = 250;
const OP_SWITCH: u16 = 251;
pub(crate) const OP_KILL: u16 = 252;
pub(crate) const OP_RETURN: u16 = 253;
pub(crate) const OP_RETURN_VALUE: u16 = 254;

// Storage classes
pub(crate) const SC_UNIFORM_CONSTANT: u32 = 0;
pub(crate) const SC_INPUT: u32 = 1;
pub(crate) const SC_UNIFORM: u32 = 2;
pub(crate) const SC_OUTPUT: u32 = 3;
pub(crate) const SC_WORKGROUP: u32 = 4;
pub(crate) const SC_PRIVATE: u32 = 6;
pub(crate) const SC_FUNCTION: u32 = 7;
pub(crate) const SC_PUSH_CONSTANT: u32 = 9;
pub(crate) const SC_STORAGE_BUFFER: u32 = 12;

// Decorations
pub(crate) const DEC_BLOCK: u32 = 2;
pub(crate) const DEC_ARRAY_STRIDE: u32 = 6;
pub(crate) const DEC_BUILTIN: u32 = 11;
pub(crate) const DEC_FLAT: u32 = 14;
pub(crate) const DEC_NON_WRITABLE: u32 = 24;
pub(crate) const DEC_NON_READABLE: u32 = 25;
pub(crate) const DEC_LOCATION: u32 = 30;
pub(crate) const DEC_INDEX: u32 = 32;
pub(crate) const DEC_BINDING: u32 = 33;
pub(crate) const DEC_DESCRIPTOR_SET: u32 = 34;
pub(crate) const DEC_OFFSET: u32 = 35;

// Capabilities
pub(crate) const CAP_SAMPLE_RATE_SHADING: u32 = 35;
pub(crate) const CAP_STORAGE_IMAGE_EXTENDED_FORMATS: u32 = 49;
pub(crate) const CAP_DERIVATIVE_CONTROL: u32 = 51;
pub(crate) const CAP_STORAGE_IMAGE_READ_WITHOUT_FORMAT: u32 = 55;
pub(crate) const CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT: u32 = 56;
pub(crate) const CAP_MULTI_VIEW: u32 = 4439;

const F16_BLOCK_ERR: &str =
    "SPIR-V: f16 in uniform/storage/immediate blocks requires 16-bit storage capability";

// Builtins
pub(crate) const BI_POSITION: u32 = 0;
pub(crate) const BI_FRAG_COORD: u32 = 15;
pub(crate) const BI_FRONT_FACING: u32 = 17;
pub(crate) const BI_SAMPLE_ID: u32 = 18;
pub(crate) const BI_SAMPLE_MASK: u32 = 20;
pub(crate) const BI_FRAG_DEPTH: u32 = 22;
pub(crate) const BI_NUM_WORKGROUPS: u32 = 24;
pub(crate) const BI_WORKGROUP_ID: u32 = 26;
pub(crate) const BI_LOCAL_INVOCATION_ID: u32 = 27;
pub(crate) const BI_GLOBAL_INVOCATION_ID: u32 = 28;
pub(crate) const BI_LOCAL_INVOCATION_INDEX: u32 = 29;
pub(crate) const BI_VERTEX_INDEX: u32 = 42;
pub(crate) const BI_INSTANCE_INDEX: u32 = 43;
pub(crate) const BI_VIEW_INDEX: u32 = 4440;

/// Options controlling WGSL -> SPIR-V 1.3 binary emission.
#[derive(Clone, Debug, Default)]
pub struct SpvOptions {
    /// Optional `override` constant values (`name -> f64`).
    pub overrides: BTreeMap<String, f64>,
    /// Optional single entry point to emit (all entry points emitted when `None`).
    pub entry_point: Option<String>,
    /// Emit native SPIR-V 16-bit floating-point (`OpTypeFloat 16`) and 16-bit storage capabilities
    /// instead of widening `f16` to `f32`.
    pub shader_f16: bool,
}

/// Compiles a validated WGSL module to a Vulkan 1.1-conformant SPIR-V 1.3 binary word vector.
pub fn emit_spv(module: &ValidatedModule, opts: &SpvOptions) -> Result<Vec<u32>, WgslError> {
    let mut b = SpvBuilder::new(module, opts);
    b.build()?;
    Ok(b.finish())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum StructLayoutMode {
    /// Function/IO struct: no `Block` and no `MemberOffset`.
    Plain,
    /// Nested struct inside a storage/push-constant block (std430): `MemberOffset`, NO `Block`.
    NestedBlock,
    /// Top-level storage/push-constant interface struct (std430): `Block` + `MemberOffset`.
    TopBlock,
    /// Nested struct inside a uniform block (std140): `MemberOffset`, `matCx2` split into `vec2`s.
    NestedUniform,
    /// Top-level uniform interface struct (std140): `Block` + `MemberOffset`, `matCx2` split.
    TopUniform,
}

impl StructLayoutMode {
    pub(crate) const fn is_block(self) -> bool { !matches!(self, Self::Plain) }
    pub(crate) const fn is_top(self) -> bool { matches!(self, Self::TopBlock | Self::TopUniform) }
    pub(crate) const fn is_uniform(self) -> bool { matches!(self, Self::NestedUniform | Self::TopUniform) }
    pub(crate) const fn child(self) -> Self {
        match self {
            Self::Plain => Self::Plain,
            Self::NestedBlock | Self::TopBlock => Self::NestedBlock,
            Self::NestedUniform | Self::TopUniform => Self::NestedUniform,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SpvType {
    Void,
    Bool,
    I32,
    U32,
    F32,
    F16,
    Vec(u8, Scalar),
    Mat(u8, u8, Scalar),
    /// Non-block struct of `c` `vecR<S>` columns for std140 uniform matrices whose column stride is `< 16`.
    UniformMatCols(u8, u8, Scalar),
    Array { elem: Box<SpvType>, len: Option<u32>, stride: Option<u32> },
    Struct { name: String, mode: StructLayoutMode },
    /// Wrapper block struct for a buffer global whose WGSL type is a non-struct (e.g. `array<u32>`).
    WrapBlock { elem: Box<SpvType>, non_writable: bool, uniform: bool },
    Image2dSampled(Scalar, bool),
    Image2dArraySampled(Scalar),
    Image3dSampled(Scalar),
    ImageCubeSampled(Scalar),
    Image2dDepth { arrayed: bool, ms: bool },
    ImageStorage { scalar: Scalar, fmt: u32, dim: u32, arrayed: bool },
    Sampler,
    SampledImage(Box<SpvType>),
    Ptr(u32, Box<SpvType>),
    Fn(Box<SpvType>, Vec<SpvType>),
}

#[derive(Clone, Debug)]
pub(crate) struct Val {
    pub(crate) id: u32,
    pub(crate) ty: Type,
}

#[derive(Clone, Debug)]
pub(crate) struct GlobalHandle {
    pub(crate) var_id: u32,
    pub(crate) storage_class: u32,
    pub(crate) ty: Type,
    /// True when the backing SPIR-V variable is a single-member wrapper block struct.
    pub(crate) wrapped_block: bool,
    pub(crate) flags: HandleFlags,
}

#[derive(Clone, Debug)]
pub(crate) struct IoField {
    pub(crate) var_id: u32,
    pub(crate) ty: Type,
    pub(crate) sample_mask: bool,
}

/// Pre-indexed module-scope symbols with logical `f16` type (empty when `!has_f16`).
#[derive(Default)]
pub(crate) struct HalfSymbols<'a> {
    pub(crate) values: HashSet<&'a str>,
    pub(crate) funcs: HashSet<&'a str>,
}

pub(crate) struct SpvBuilder<'a> {
    pub(crate) module: &'a ValidatedModule,
    pub(crate) opts: &'a SpvOptions,
    pub(crate) has_f16: bool,
    pub(crate) half_syms: HalfSymbols<'a>,
    next_id: u32,
    pub(crate) glsl_ext_id: u32,
    pub(crate) need_sample_rate_shading: bool,
    pub(crate) need_multi_view: bool,
    pub(crate) need_sampled_image_non_uniform: bool,
    pub(crate) need_image_query: bool,
    pub(crate) need_derivative_control: bool,
    pub(crate) need_storage_ext_formats: bool,
    pub(crate) need_storage_read_without_fmt: bool,
    pub(crate) need_storage_write_without_fmt: bool,
    pub(crate) f16_caps: f16::F16Caps,
    pub(crate) subgroup_caps: subgroup::SubgroupCaps,
    pub(crate) entry_points: Vec<u32>,
    pub(crate) exec_modes: Vec<u32>,
    pub(crate) decorations: Vec<u32>,
    pub(crate) types_consts: Vec<u32>,
    pub(crate) functions: Vec<u32>,
    pub(crate) type_ids: HashMap<SpvType, u32>,
    pub(crate) const_u32_lo: [u32; 16],
    pub(crate) const_u32: HashMap<u32, u32>,
    pub(crate) const_i32_lo: [u32; 16],
    pub(crate) const_i32: HashMap<i32, u32>,
    pub(crate) const_f32: HashMap<u32, u32>,
    pub(crate) const_f16: HashMap<u16, u32>,
    pub(crate) const_bool: [u32; 2],
    pub(crate) globals: HashMap<String, GlobalHandle>,
    pub(crate) helper_fns: HashMap<String, (u32, Type, Vec<Type>)>,
    pub(crate) reachable_globals: Option<HashSet<&'a str>>,
}

impl<'a> SpvBuilder<'a> {
    fn new(module: &'a ValidatedModule, opts: &'a SpvOptions) -> Self {
        let has_f16 = f16::module_has_f16(module);
        let half_syms = if has_f16 { HalfSymbols::new(module) } else { HalfSymbols::default() };
        Self {
            module, opts, has_f16, half_syms,
            next_id: 2, // id 1 reserved for GLSL.std.450 OpExtInstImport
            glsl_ext_id: 1,
            need_sample_rate_shading: false,
            need_multi_view: false,
            need_sampled_image_non_uniform: false,
            need_image_query: false,
            need_derivative_control: false,
            need_storage_ext_formats: false,
            need_storage_read_without_fmt: false,
            need_storage_write_without_fmt: false,
            f16_caps: f16::F16Caps::default(),
            subgroup_caps: subgroup::SubgroupCaps::default(),
            entry_points: Vec::new(),
            exec_modes: Vec::new(),
            decorations: Vec::new(),
            types_consts: Vec::new(),
            functions: Vec::new(),
            type_ids: HashMap::new(),
            const_u32_lo: [0; 16],
            const_u32: HashMap::new(),
            const_i32_lo: [0; 16],
            const_i32: HashMap::new(),
            const_f32: HashMap::new(),
            const_f16: HashMap::new(),
            const_bool: [0; 2],
            globals: HashMap::new(),
            helper_fns: HashMap::new(),
            reachable_globals: None,
        }
    }

    pub(crate) fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub(crate) fn spv_type_for(&self, ty: &Type, block: bool) -> Result<SpvType, WgslError> {
        let mode = if block { StructLayoutMode::NestedBlock } else { StructLayoutMode::Plain };
        self.spv_type_with_mode(ty, mode)
    }

    pub(crate) fn spv_type_top_block(&self, ty: &Type) -> Result<SpvType, WgslError> {
        self.spv_type_with_mode(ty, StructLayoutMode::TopBlock)
    }

    pub(crate) fn spv_type_for_sc(&self, ty: &Type, sc: u32) -> Result<SpvType, WgslError> {
        let mode = match sc {
            SC_UNIFORM => StructLayoutMode::NestedUniform,
            SC_STORAGE_BUFFER | SC_PUSH_CONSTANT => StructLayoutMode::NestedBlock,
            _ => StructLayoutMode::Plain,
        };
        self.spv_type_with_mode(ty, mode)
    }

    pub(crate) fn spv_type_with_mode(&self, ty: &Type, mode: StructLayoutMode) -> Result<SpvType, WgslError> {
        let (in_block, native_f16) = (mode.is_block(), self.native_f16());
        if in_block && !native_f16 && matches!(ty, Type::Scalar(Scalar::F16) | Type::Vec(_, Scalar::F16) | Type::Mat(_, _, Scalar::F16)) {
            return Err(WgslError::msg(F16_BLOCK_ERR));
        }
        let child_mode = mode.child();
        Ok(match ty {
            Type::Void => SpvType::Void,
            Type::Scalar(Scalar::Bool) => SpvType::Bool,
            Type::Scalar(Scalar::I32) | Type::Atomic(Scalar::I32) => SpvType::I32,
            Type::Scalar(Scalar::U32) | Type::Atomic(Scalar::U32) => SpvType::U32,
            Type::Scalar(Scalar::F32) => SpvType::F32,
            Type::Scalar(Scalar::F16) => if native_f16 { SpvType::F16 } else { SpvType::F32 },
            Type::Vec(n, s) => SpvType::Vec(*n, self.spv_scalar(*s)),
            Type::Mat(c, r, s) => SpvType::Mat(*c, *r, self.spv_scalar(*s)),
            Type::Array { elem, len, stride } if mode.is_uniform() => {
                if let Type::Mat(c, r, s) = **elem && matrix::is_split_uniform_mat(r, s) {
                    if s == Scalar::F16 && !native_f16 { return Err(WgslError::msg(F16_BLOCK_ERR)); }
                    let spv_s = self.spv_scalar(s);
                    let min_bytes = u32::from(c) * matrix::mat_col_stride(r, spv_s);
                    SpvType::Array {
                        elem: Box::new(SpvType::UniformMatCols(c, r, spv_s)),
                        len: *len,
                        stride: Some(round_up((*stride).max(min_bytes), 16)),
                    }
                } else {
                    SpvType::Array { elem: Box::new(self.spv_type_with_mode(elem, child_mode)?), len: *len, stride: Some(*stride) }
                }
            }
            Type::Array { elem, len, stride } => SpvType::Array {
                elem: Box::new(self.spv_type_with_mode(elem, child_mode)?),
                len: *len,
                stride: if in_block { Some(*stride) } else { None },
            },
            Type::Struct(name) => {
                if mode.is_uniform()
                    && !native_f16
                    && let Some(sl) = self.module.struct_layout_for(name, true)
                    && sl.fields.iter().any(|f| matches!(f.ty, Type::Mat(_, _, Scalar::F16)))
                {
                    return Err(WgslError::msg(F16_BLOCK_ERR));
                }
                SpvType::Struct { name: name.clone(), mode }
            }
            Type::Texture2d(s) => SpvType::Image2dSampled(spv_sampled_scalar(*s), false),
            Type::Texture2dArray(s) => SpvType::Image2dArraySampled(spv_sampled_scalar(*s)),
            Type::Texture3d(s) => SpvType::Image3dSampled(spv_sampled_scalar(*s)),
            Type::TextureCube(s) => SpvType::ImageCubeSampled(spv_sampled_scalar(*s)),
            Type::TextureDepth2d => SpvType::Image2dDepth { arrayed: false, ms: false },
            Type::TextureStorage2d { format, .. } => {
                let (scalar, fmt, _) = storage_format_info(format)?;
                SpvType::ImageStorage { scalar, fmt, dim: 1, arrayed: false }
            }
            Type::BindingArray { elem, len } => SpvType::Array { elem: Box::new(self.spv_type_for(elem, false)?), len: Some(*len), stride: None },
            Type::Sampler | Type::SamplerComparison => SpvType::Sampler,
            other => {
                return Err(WgslError::msg(format!("SPIR-V emitter: unsupported type {other:?}")));
            }
        })
    }

    pub(crate) fn intern_type(&mut self, ty: SpvType) -> Result<u32, WgslError> {
        if let Some(&id) = self.type_ids.get(&ty) {
            return Ok(id);
        }
        let id = match &ty {
            SpvType::Void => {
                let id = self.alloc_id();
                push_inst(&mut self.types_consts, OP_TYPE_VOID, &[id]);
                id
            }
            SpvType::Bool => {
                let id = self.alloc_id();
                push_inst(&mut self.types_consts, OP_TYPE_BOOL, &[id]);
                id
            }
            SpvType::I32 => {
                let id = self.alloc_id();
                push_inst(&mut self.types_consts, OP_TYPE_INT, &[id, 32, 1]);
                id
            }
            SpvType::U32 => {
                let id = self.alloc_id();
                push_inst(&mut self.types_consts, OP_TYPE_INT, &[id, 32, 0]);
                id
            }
            SpvType::F32 => {
                let id = self.alloc_id();
                push_inst(&mut self.types_consts, OP_TYPE_FLOAT, &[id, 32]);
                id
            }
            SpvType::F16 => {
                self.f16_caps.float16 = true;
                let id = self.alloc_id();
                push_inst(&mut self.types_consts, OP_TYPE_FLOAT, &[id, 16]);
                id
            }
            SpvType::Vec(n, s) => {
                let elem = self.intern_type(match self.spv_scalar(*s) {
                    Scalar::Bool => SpvType::Bool,
                    Scalar::I32 => SpvType::I32,
                    Scalar::U32 => SpvType::U32,
                    Scalar::F16 => SpvType::F16,
                    Scalar::F32 => SpvType::F32,
                })?;
                let id = self.alloc_id();
                push_inst(&mut self.types_consts, OP_TYPE_VECTOR, &[id, elem, u32::from(*n)]);
                id
            }
            SpvType::Mat(c, r, s) => {
                let col_id = self.intern_type(SpvType::Vec(*r, *s))?;
                let id = self.alloc_id();
                push_inst(&mut self.types_consts, OP_TYPE_MATRIX, &[id, col_id, u32::from(*c)]);
                id
            }
            SpvType::Array { elem, len, stride } => {
                let elem_id = self.intern_type((**elem).clone())?;
                let id = if let Some(n) = len {
                    let len_id = self.intern_const_u32(*n)?;
                    let id = self.alloc_id();
                    push_inst(&mut self.types_consts, OP_TYPE_ARRAY, &[id, elem_id, len_id]);
                    id
                } else {
                    let id = self.alloc_id();
                    push_inst(&mut self.types_consts, OP_TYPE_RUNTIME_ARRAY, &[id, elem_id]);
                    id
                };
                if let Some(st) = stride {
                    push_inst(&mut self.decorations, OP_DECORATE, &[id, DEC_ARRAY_STRIDE, *st]);
                }
                id
            }
            SpvType::UniformMatCols(c, r, s) => self.intern_uniform_mat_cols(*c, *r, *s)?,
            SpvType::Struct { name, mode } => self.intern_struct_type(name, *mode)?,
            SpvType::WrapBlock { elem, non_writable, uniform } => {
                self.intern_wrap_block(elem, *non_writable, *uniform)?
            }
            SpvType::Image2dSampled(s, ms) => self.intern_image(*s, 1, false, false, *ms)?,
            SpvType::Image2dArraySampled(s) => self.intern_image(*s, 1, false, true, false)?,
            SpvType::Image3dSampled(s) => self.intern_image(*s, 2, false, false, false)?,
            SpvType::ImageCubeSampled(s) => self.intern_image(*s, 3, false, false, false)?,
            SpvType::Image2dDepth { arrayed, ms } => self.intern_image(Scalar::F32, 1, true, *arrayed, *ms)?,
            SpvType::ImageStorage { scalar, fmt, dim, arrayed } => self.intern_storage_image(*scalar, *fmt, *dim, *arrayed)?,
            SpvType::Sampler => {
                let id = self.alloc_id();
                push_inst(&mut self.types_consts, OP_TYPE_SAMPLER, &[id]);
                id
            }
            SpvType::SampledImage(img) => self.intern_sampled_image((**img).clone())?,
            SpvType::Ptr(sc, inner) => {
                if self.native_f16() && self.spv_type_contains_f16(inner) {
                    self.record_f16_storage_class(*sc);
                }
                let inner_id = self.intern_type((**inner).clone())?;
                let id = self.alloc_id();
                push_inst(&mut self.types_consts, OP_TYPE_POINTER, &[id, *sc, inner_id]);
                id
            }
            SpvType::Fn(ret, params) => {
                let ret_id = self.intern_type((**ret).clone())?;
                let id = self.alloc_id();
                let (mut stack, mut heap) = ([0u32; 8], Vec::new());
                let pids = if params.len() <= stack.len() {
                    &mut stack[..params.len()]
                } else {
                    heap.resize(params.len(), 0);
                    heap.as_mut_slice()
                };
                for (slot, p) in pids.iter_mut().zip(params) {
                    *slot = self.intern_type(p.clone())?;
                }
                push_inst_parts(&mut self.types_consts, OP_TYPE_FUNCTION, &[id, ret_id], pids);
                id
            }
        };
        self.type_ids.insert(ty, id);
        Ok(id)
    }

    pub(crate) fn intern_const_u32(&mut self, v: u32) -> Result<u32, WgslError> {
        if v < 16 && self.const_u32_lo[v as usize] != 0 { return Ok(self.const_u32_lo[v as usize]); }
        if v >= 16 && let Some(&id) = self.const_u32.get(&v) { return Ok(id); }
        let ty = self.intern_type(SpvType::U32)?;
        let id = self.alloc_id();
        push_inst(&mut self.types_consts, OP_CONSTANT, &[ty, id, v]);
        if v < 16 { self.const_u32_lo[v as usize] = id; } else { self.const_u32.insert(v, id); }
        Ok(id)
    }

    pub(crate) fn intern_const_i32(&mut self, v: i32) -> Result<u32, WgslError> {
        let lo = (0..16).contains(&v);
        if lo && self.const_i32_lo[v as usize] != 0 { return Ok(self.const_i32_lo[v as usize]); }
        if !lo && let Some(&id) = self.const_i32.get(&v) { return Ok(id); }
        let ty = self.intern_type(SpvType::I32)?;
        let id = self.alloc_id();
        push_inst(&mut self.types_consts, OP_CONSTANT, &[ty, id, v as u32]);
        if lo { self.const_i32_lo[v as usize] = id; } else { self.const_i32.insert(v, id); }
        Ok(id)
    }

    pub(crate) fn intern_const_f32(&mut self, v: f32) -> Result<u32, WgslError> {
        let bits = v.to_bits();
        if let Some(&id) = self.const_f32.get(&bits) {
            return Ok(id);
        }
        let ty = self.intern_type(SpvType::F32)?;
        let id = self.alloc_id();
        push_inst(&mut self.types_consts, OP_CONSTANT, &[ty, id, bits]);
        self.const_f32.insert(bits, id);
        Ok(id)
    }

    pub(crate) fn intern_const_bool(&mut self, v: bool) -> Result<u32, WgslError> {
        let slot = usize::from(v);
        if self.const_bool[slot] != 0 { return Ok(self.const_bool[slot]); }
        let ty = self.intern_type(SpvType::Bool)?;
        let id = self.alloc_id();
        let op = if v { OP_CONSTANT_TRUE } else { OP_CONSTANT_FALSE };
        push_inst(&mut self.types_consts, op, &[ty, id]);
        self.const_bool[slot] = id;
        Ok(id)
    }

    fn build(&mut self) -> Result<(), WgslError> {
        // 1. Emit reachable global variables (Uniform, StorageBuffer, PushConstant, UniformConstant, Private, Workgroup).
        let module = self.module;
        let (rf, rg) = self.opts.entry_point.as_deref().map(|ep| ptr_wg::collect_reachable(module, ep)).unzip();
        self.reachable_globals = rg;
        let mut priv_consts = PrivConstCtx::default();
        for g in module.globals() {
            if self.reachable_globals.as_ref().is_some_and(|rg| !rg.contains(g.name.as_str())) { continue; }
            let (mut decorate_non_writable, mut flags) = (false, HandleFlags::default());
            let mut init_id = None;
            let (sc, block_ty, wrapped) = match g.space {
                AddressSpace::Uniform => {
                    reject_runtime_array(module, &g.ty)?;
                    let is_struct = matches!(g.ty, Type::Struct(_));
                    if is_struct {
                        (SC_UNIFORM, self.spv_type_with_mode(&g.ty, StructLayoutMode::TopUniform)?, false)
                    } else {
                        let inner = self.spv_type_with_mode(&g.ty, StructLayoutMode::NestedUniform)?;
                        (
                            SC_UNIFORM,
                            SpvType::WrapBlock { elem: Box::new(inner), non_writable: false, uniform: true },
                            true,
                        )
                    }
                }
                AddressSpace::Immediate => {
                    reject_runtime_array(module, &g.ty)?;
                    let is_struct = matches!(g.ty, Type::Struct(_));
                    if is_struct {
                        (SC_PUSH_CONSTANT, self.spv_type_top_block(&g.ty)?, false)
                    } else {
                        let inner = self.spv_type_for(&g.ty, true)?;
                        (
                            SC_PUSH_CONSTANT,
                            SpvType::WrapBlock { elem: Box::new(inner), non_writable: false, uniform: false },
                            true,
                        )
                    }
                }
                AddressSpace::Storage => {
                    let nw = g.access == Some(AccessMode::Read);
                    if validate_storage_runtime_array(module, &g.ty)? {
                        decorate_non_writable = nw;
                        (SC_STORAGE_BUFFER, self.spv_type_top_block(&g.ty)?, false)
                    } else {
                        let inner = self.spv_type_for(&g.ty, true)?;
                        (
                            SC_STORAGE_BUFFER,
                            SpvType::WrapBlock { elem: Box::new(inner), non_writable: nw, uniform: false },
                            true,
                        )
                    }
                }
                AddressSpace::Handle => {
                    if let Type::TextureStorage2d { format, access } = &g.ty {
                        let (_, spv_fmt, ext) = storage_format_info(format)?;
                        if ext {
                            self.need_storage_ext_formats = true;
                        }
                        if spv_fmt == 0 {
                            if *access != AccessMode::Read {
                                self.need_storage_write_without_fmt = true;
                            }
                            if *access != AccessMode::Write {
                                self.need_storage_read_without_fmt = true;
                            }
                        }
                    }
                    flags = self.global_handle_flags(&g.name);
                    let inner = self.handle_spv_type(&g.ty, flags)?;
                    (SC_UNIFORM_CONSTANT, inner, false)
                }
                AddressSpace::Private => {
                    reject_runtime_array(module, &g.ty)?;
                    let inner = self.spv_type_for(&g.ty, false)?;
                    if let Some(expr) = module
                        .ast
                        .globals
                        .iter()
                        .find(|decl| decl.name == g.name)
                        .and_then(|decl| decl.init.as_ref())
                    {
                        init_id = Some(self.emit_private_const_init(&g.ty, expr, 0, &mut priv_consts)?);
                    }
                    (SC_PRIVATE, inner, false)
                }
                AddressSpace::Workgroup => {
                    reject_runtime_array(module, &g.ty)?;
                    (SC_WORKGROUP, self.spv_type_for(&g.ty, false)?, false)
                }
                _ => continue,
            };
            let ptr_ty = self.intern_type(SpvType::Ptr(sc, Box::new(block_ty)))?;
            let var_id = self.alloc_id();
            if let Some(init) = init_id {
                push_inst(&mut self.types_consts, OP_VARIABLE, &[ptr_ty, var_id, sc, init]);
            } else {
                push_inst(&mut self.types_consts, OP_VARIABLE, &[ptr_ty, var_id, sc]);
            }
            if let Some(gr) = g.group {
                push_inst(&mut self.decorations, OP_DECORATE, &[var_id, DEC_DESCRIPTOR_SET, gr]);
            }
            if let Some(bi) = g.binding {
                push_inst(&mut self.decorations, OP_DECORATE, &[var_id, DEC_BINDING, bi]);
            }
            if decorate_non_writable {
                push_inst(&mut self.decorations, OP_DECORATE, &[var_id, DEC_NON_WRITABLE]);
            }
            if let Type::TextureStorage2d { access, .. } = &g.ty {
                match access {
                    AccessMode::Write => {
                        push_inst(&mut self.decorations, OP_DECORATE, &[var_id, DEC_NON_READABLE]);
                    }
                    AccessMode::Read => {
                        push_inst(&mut self.decorations, OP_DECORATE, &[var_id, DEC_NON_WRITABLE]);
                    }
                    AccessMode::ReadWrite => {}
                }
            }
            self.globals.insert(
                g.name.clone(),
                GlobalHandle { var_id, storage_class: sc, ty: g.ty.clone(), wrapped_block: wrapped, flags },
            );
        }

        // 2. Emit helper functions first so entry points can call them.
        for f in topo_sorted_helpers(&module.ast.functions) {
            if rf.as_ref().is_some_and(|fns| !fns.contains(f.name.as_str())) { continue; }
            expr::emit_helper_fn(self, f)?;
        }

        // 3. Emit entry points.
        for f in &module.ast.functions {
            if let Some(stage) = entry_stage(&f.attrs) {
                if self.opts.entry_point.as_deref().is_some_and(|n| n != f.name) { continue; }
                expr::emit_entry_point(self, f, stage)?;
            }
        }
        if self.entry_points.is_empty() && let Some(ep) = self.opts.entry_point.as_deref() {
            return Err(WgslError::msg(format!("SPIR-V: entry point '{ep}' not found")));
        }
        Ok(())
    }

    fn finish(self) -> Vec<u32> {
        let mut out = Vec::with_capacity(
            64 + self.entry_points.len()
                + self.exec_modes.len()
                + self.decorations.len()
                + self.types_consts.len()
                + self.functions.len(),
        );
        // Header
        out.extend_from_slice(&[SPIRV_MAGIC, SPIRV_VERSION_1_3, 0, self.next_id, 0]);
        // Capabilities
        push_inst(&mut out, OP_CAPABILITY, &[1]); // Shader
        if self.need_sample_rate_shading { push_inst(&mut out, OP_CAPABILITY, &[CAP_SAMPLE_RATE_SHADING]); }
        if self.need_storage_ext_formats { push_inst(&mut out, OP_CAPABILITY, &[CAP_STORAGE_IMAGE_EXTENDED_FORMATS]); }
        if self.need_image_query { push_inst(&mut out, OP_CAPABILITY, &[50]); } // ImageQuery
        if self.need_derivative_control { push_inst(&mut out, OP_CAPABILITY, &[CAP_DERIVATIVE_CONTROL]); }
        if self.need_storage_read_without_fmt { push_inst(&mut out, OP_CAPABILITY, &[CAP_STORAGE_IMAGE_READ_WITHOUT_FORMAT]); }
        if self.need_storage_write_without_fmt { push_inst(&mut out, OP_CAPABILITY, &[CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT]); }
        self.subgroup_caps.emit(&mut out);
        if self.need_multi_view { push_inst(&mut out, OP_CAPABILITY, &[CAP_MULTI_VIEW]); }
        self.emit_f16_capabilities(&mut out);
        self.emit_binding_array_caps_and_ext(&mut out);
        // GLSL.std.450 import
        push_inst_str(&mut out, OP_EXT_INST_IMPORT, &[self.glsl_ext_id], "GLSL.std.450", &[]);
        // MemoryModel Logical(0) GLSL450(1)
        push_inst(&mut out, OP_MEMORY_MODEL, &[0, 1]);
        out.extend_from_slice(&self.entry_points);
        out.extend_from_slice(&self.exec_modes);
        out.extend_from_slice(&self.decorations);
        out.extend_from_slice(&self.types_consts);
        out.extend_from_slice(&self.functions);
        out
    }
}

pub(crate) fn entry_stage(attrs: &[Attribute]) -> Option<WgslStage> {
    for a in attrs {
        match a.name.as_str() {
            "vertex" => return Some(WgslStage::Vertex),
            "fragment" => return Some(WgslStage::Fragment),
            "compute" => return Some(WgslStage::Compute),
            _ => {}
        }
    }
    None
}