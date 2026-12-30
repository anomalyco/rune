//! HLSL SM 5.1 builtin lowering and on-demand helper emission (pack/unpack, bit manipulation,
//! inverse hyperbolic, derivative, guarded integer div/mod, `arrayLength`, and `atomic*`).

#![forbid(unsafe_code)]

use std::fmt::Write as _;

use super::HlslWriter;
use super::helpers::{
    HLSL_I32_MIN, HLSL_SIGN_HELPERS, format_hlsl_f32, hlsl_ident, is_abstract_literal,
};
use super::ptr::PtrTarget;
use super::storage::{raw_load_expr, unwrap_addr_of};
use crate::ast::{Expr, Literal, Module, TemplateArg, TypeExpr, UnOp, visit_module_calls};
use crate::check::{Scalar, Type};

/// Bitmask of WGSL builtins referenced anywhere in a module (including type, template, and
/// attribute arguments) plus whether any function body uses `/` or `/=` or `%` or `%=`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct HlslBuiltinMask(u64);

impl HlslBuiltinMask {
    const SIGN: Self = Self(1u64 << 0);
    const UNPACK_2X16_FLOAT: Self = Self(1u64 << 1);
    const UNPACK_2X16_UNORM: Self = Self(1u64 << 2);
    const UNPACK_2X16_SNORM: Self = Self(1u64 << 3);
    const UNPACK_4X8_UNORM: Self = Self(1u64 << 4);
    const UNPACK_4X8_SNORM: Self = Self(1u64 << 5);
    const PACK_2X16_FLOAT: Self = Self(1u64 << 6);
    const PACK_2X16_UNORM: Self = Self(1u64 << 7);
    const PACK_2X16_SNORM: Self = Self(1u64 << 8);
    const PACK_4X8_UNORM: Self = Self(1u64 << 9);
    const PACK_4X8_SNORM: Self = Self(1u64 << 10);
    const ARRAY_LENGTH: Self = Self(1u64 << 11);
    const ATOMIC_COMPARE_EXCHANGE_WEAK: Self = Self(1u64 << 12);
    const COUNT_LEADING_ZEROS: Self = Self(1u64 << 13);
    const COUNT_TRAILING_ZEROS: Self = Self(1u64 << 14);
    const FIRST_LEADING_BIT: Self = Self(1u64 << 15);
    const FIRST_TRAILING_BIT: Self = Self(1u64 << 16);
    const EXTRACT_BITS: Self = Self(1u64 << 17);
    const INSERT_BITS: Self = Self(1u64 << 18);
    const ACOSH: Self = Self(1u64 << 19);
    const ASINH: Self = Self(1u64 << 20);
    const ATANH: Self = Self(1u64 << 21);
    const FWIDTH_COARSE: Self = Self(1u64 << 22);
    const FWIDTH_FINE: Self = Self(1u64 << 23);
    const ATOMIC_LOAD: Self = Self(1u64 << 24);
    const ATOMIC_STORE: Self = Self(1u64 << 25);
    const ATOMIC_ADD: Self = Self(1u64 << 26);
    const ATOMIC_SUB: Self = Self(1u64 << 27);
    const ATOMIC_AND: Self = Self(1u64 << 28);
    const ATOMIC_OR: Self = Self(1u64 << 29);
    const ATOMIC_XOR: Self = Self(1u64 << 30);
    const ATOMIC_EXCHANGE: Self = Self(1u64 << 31);
    const ATOMIC_MIN: Self = Self(1u64 << 32);
    const ATOMIC_MAX: Self = Self(1u64 << 33);
    pub(super) const TEXTURE_DIMENSIONS: Self = Self(1u64 << 34);
    pub(super) const TEXTURE_NUM_LAYERS: Self = Self(1u64 << 35);
    pub(super) const TEXTURE_NUM_LEVELS: Self = Self(1u64 << 36);
    pub(super) const TEXTURE_NUM_SAMPLES: Self = Self(1u64 << 37);
    const HAS_FN_DIV: Self = Self(1u64 << 38);
    const HAS_FN_MOD: Self = Self(1u64 << 39);

    const BASE_BUILTIN_CALLS: Self = Self(
        Self::SIGN.0 | Self::UNPACK_2X16_FLOAT.0 | Self::UNPACK_2X16_UNORM.0 | Self::UNPACK_2X16_SNORM.0
            | Self::UNPACK_4X8_UNORM.0 | Self::UNPACK_4X8_SNORM.0 | Self::PACK_2X16_FLOAT.0
            | Self::PACK_2X16_UNORM.0 | Self::PACK_2X16_SNORM.0 | Self::PACK_4X8_UNORM.0
            | Self::PACK_4X8_SNORM.0 | Self::ARRAY_LENGTH.0 | Self::ATOMIC_COMPARE_EXCHANGE_WEAK.0
            | Self::COUNT_LEADING_ZEROS.0 | Self::COUNT_TRAILING_ZEROS.0 | Self::FIRST_LEADING_BIT.0
            | Self::FIRST_TRAILING_BIT.0 | Self::EXTRACT_BITS.0 | Self::INSERT_BITS.0
            | Self::ACOSH.0 | Self::ASINH.0 | Self::ATANH.0 | Self::FWIDTH_COARSE.0 | Self::FWIDTH_FINE.0,
    );

    const RW_ATOMIC_CALLS: Self = Self(
        Self::ATOMIC_LOAD.0 | Self::ATOMIC_STORE.0 | Self::ATOMIC_ADD.0 | Self::ATOMIC_SUB.0
            | Self::ATOMIC_AND.0 | Self::ATOMIC_OR.0 | Self::ATOMIC_XOR.0 | Self::ATOMIC_EXCHANGE.0
            | Self::ATOMIC_MIN.0 | Self::ATOMIC_MAX.0,
    );

    pub(super) const TEXTURE_DIM_CALLS: Self = Self(
        Self::TEXTURE_DIMENSIONS.0 | Self::TEXTURE_NUM_LAYERS.0 | Self::TEXTURE_NUM_LEVELS.0
            | Self::TEXTURE_NUM_SAMPLES.0,
    );

    #[inline]
    pub(super) const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

fn hlsl_builtin_bit(name: &str) -> u64 {
    match name {
        "sign" => HlslBuiltinMask::SIGN.0,
        "unpack2x16float" => HlslBuiltinMask::UNPACK_2X16_FLOAT.0,
        "unpack2x16unorm" => HlslBuiltinMask::UNPACK_2X16_UNORM.0,
        "unpack2x16snorm" => HlslBuiltinMask::UNPACK_2X16_SNORM.0,
        "unpack4x8unorm" => HlslBuiltinMask::UNPACK_4X8_UNORM.0,
        "unpack4x8snorm" => HlslBuiltinMask::UNPACK_4X8_SNORM.0,
        "pack2x16float" => HlslBuiltinMask::PACK_2X16_FLOAT.0,
        "pack2x16unorm" => HlslBuiltinMask::PACK_2X16_UNORM.0,
        "pack2x16snorm" => HlslBuiltinMask::PACK_2X16_SNORM.0,
        "pack4x8unorm" => HlslBuiltinMask::PACK_4X8_UNORM.0,
        "pack4x8snorm" => HlslBuiltinMask::PACK_4X8_SNORM.0,
        "arrayLength" => HlslBuiltinMask::ARRAY_LENGTH.0,
        "atomicCompareExchangeWeak" => HlslBuiltinMask::ATOMIC_COMPARE_EXCHANGE_WEAK.0,
        "countLeadingZeros" => HlslBuiltinMask::COUNT_LEADING_ZEROS.0,
        "countTrailingZeros" => HlslBuiltinMask::COUNT_TRAILING_ZEROS.0,
        "firstLeadingBit" => HlslBuiltinMask::FIRST_LEADING_BIT.0,
        "firstTrailingBit" => HlslBuiltinMask::FIRST_TRAILING_BIT.0,
        "extractBits" => HlslBuiltinMask::EXTRACT_BITS.0,
        "insertBits" => HlslBuiltinMask::INSERT_BITS.0,
        "acosh" => HlslBuiltinMask::ACOSH.0,
        "asinh" => HlslBuiltinMask::ASINH.0,
        "atanh" => HlslBuiltinMask::ATANH.0,
        "fwidthCoarse" => HlslBuiltinMask::FWIDTH_COARSE.0,
        "fwidthFine" => HlslBuiltinMask::FWIDTH_FINE.0,
        "atomicLoad" => HlslBuiltinMask::ATOMIC_LOAD.0,
        "atomicStore" => HlslBuiltinMask::ATOMIC_STORE.0,
        "atomicAdd" => HlslBuiltinMask::ATOMIC_ADD.0,
        "atomicSub" => HlslBuiltinMask::ATOMIC_SUB.0,
        "atomicAnd" => HlslBuiltinMask::ATOMIC_AND.0,
        "atomicOr" => HlslBuiltinMask::ATOMIC_OR.0,
        "atomicXor" => HlslBuiltinMask::ATOMIC_XOR.0,
        "atomicExchange" => HlslBuiltinMask::ATOMIC_EXCHANGE.0,
        "atomicMin" => HlslBuiltinMask::ATOMIC_MIN.0,
        "atomicMax" => HlslBuiltinMask::ATOMIC_MAX.0,
        "textureDimensions" => HlslBuiltinMask::TEXTURE_DIMENSIONS.0,
        "textureNumLayers" => HlslBuiltinMask::TEXTURE_NUM_LAYERS.0,
        "textureNumLevels" => HlslBuiltinMask::TEXTURE_NUM_LEVELS.0,
        "textureNumSamples" => HlslBuiltinMask::TEXTURE_NUM_SAMPLES.0,
        _ => 0,
    }
}

/// Scans `module` once for all flags set in `target`, returning early once all requested call bits
/// (and both `div`/`mod` flags when either is requested) have been observed.
pub(super) fn scan_hlsl_builtins(module: &Module, target: HlslBuiltinMask) -> HlslBuiltinMask {
    if target.0 == 0 {
        return HlslBuiltinMask::default();
    }
    let div_mod_bits = HlslBuiltinMask::HAS_FN_DIV.0 | HlslBuiltinMask::HAS_FN_MOD.0;
    let call_target = target.0 & !div_mod_bits;
    let want_div_mod = (target.0 & div_mod_bits) != 0;
    let mut found = 0u64;
    let mut div_mod = (false, false);
    visit_module_calls(
        module,
        &mut |name| {
            found |= hlsl_builtin_bit(name);
            (found & call_target) == call_target
        },
        want_div_mod.then_some(&mut div_mod),
    );
    if div_mod.0 {
        found |= HlslBuiltinMask::HAS_FN_DIV.0;
    }
    if div_mod.1 {
        found |= HlslBuiltinMask::HAS_FN_MOD.0;
    }
    HlslBuiltinMask(found & target.0)
}

const HLSL_PACK_UNPACK_HELPERS: &[(HlslBuiltinMask, &str)] = &[
    (
        HlslBuiltinMask::UNPACK_2X16_FLOAT,
        "float2 _rune_unpack2x16float(uint x) { return float2(f16tof32(x & 0xffffu), f16tof32(x >> 16u)); }\n",
    ),
    (
        HlslBuiltinMask::UNPACK_2X16_UNORM,
        "float2 _rune_unpack2x16unorm(uint x) { return float2(x & 0xffffu, x >> 16u) / 65535.0; }\n",
    ),
    (
        HlslBuiltinMask::UNPACK_2X16_SNORM,
        "float2 _rune_unpack2x16snorm(uint x) { return clamp(float2(asint(x << 16u) >> 16, asint(x) >> 16) / 32767.0, -1.0, 1.0); }\n",
    ),
    (
        HlslBuiltinMask::UNPACK_4X8_UNORM,
        "float4 _rune_unpack4x8unorm(uint x) { return float4(x & 0xffu, (x >> 8u) & 0xffu, (x >> 16u) & 0xffu, (x >> 24u) & 0xffu) / 255.0; }\n",
    ),
    (
        HlslBuiltinMask::UNPACK_4X8_SNORM,
        "float4 _rune_unpack4x8snorm(uint x) { return clamp(float4(asint(x << 24u) >> 24, asint(x << 16u) >> 24, asint(x << 8u) >> 24, asint(x) >> 24) / 127.0, -1.0, 1.0); }\n",
    ),
    (
        HlslBuiltinMask::PACK_2X16_FLOAT,
        "uint _rune_pack2x16float(float2 v) { uint2 p = f32tof16(v); return (p.x & 0xffffu) | (p.y << 16u); }\n",
    ),
    (
        HlslBuiltinMask::PACK_2X16_UNORM,
        "uint _rune_pack2x16unorm(float2 v) { uint2 p = (uint2)round(saturate(v) * 65535.0); return (p.x & 0xffffu) | (p.y << 16u); }\n",
    ),
    (
        HlslBuiltinMask::PACK_2X16_SNORM,
        "uint _rune_pack2x16snorm(float2 v) { uint2 p = asuint((int2)round(clamp(v, -1.0, 1.0) * 32767.0)); return (p.x & 0xffffu) | ((p.y & 0xffffu) << 16u); }\n",
    ),
    (
        HlslBuiltinMask::PACK_4X8_UNORM,
        "uint _rune_pack4x8unorm(float4 v) { uint4 p = (uint4)round(saturate(v) * 255.0); return p.x | (p.y << 8u) | (p.z << 16u) | (p.w << 24u); }\n",
    ),
    (
        HlslBuiltinMask::PACK_4X8_SNORM,
        "uint _rune_pack4x8snorm(float4 v) { uint4 p = asuint((int4)round(clamp(v, -1.0, 1.0) * 127.0)) & 0xffu; return p.x | (p.y << 8u) | (p.z << 16u) | (p.w << 24u); }\n",
    ),
];

impl<'a> HlslWriter<'a> {
    pub(super) fn write_builtin_helpers(&mut self) {
        let has_rw = self.has_rw_storage();
        let mut target = HlslBuiltinMask::BASE_BUILTIN_CALLS
            .union(HlslBuiltinMask::HAS_FN_DIV)
            .union(HlslBuiltinMask::HAS_FN_MOD);
        if has_rw {
            target = target.union(HlslBuiltinMask::RW_ATOMIC_CALLS);
        }
        let mask = scan_hlsl_builtins(&self.module.ast, target);
        if mask.contains(HlslBuiltinMask::SIGN) {
            self.out.push_str(HLSL_SIGN_HELPERS);
        }
        let start_len = self.out.len();
        for &(flag, def) in HLSL_PACK_UNPACK_HELPERS {
            if mask.contains(flag) {
                self.out.push_str(def);
            }
        }
        self.write_bit_helpers(mask);
        self.write_float_builtin_helpers(mask);
        if mask.contains(HlslBuiltinMask::ARRAY_LENGTH) {
            self.out.push_str(
                "uint _rune_array_len_ro(ByteAddressBuffer _b, uint _off, uint _stride) { uint _s; _b.GetDimensions(_s); return (_s > _off) ? ((_s - _off) / _stride) : 0u; }\n\
                 uint _rune_array_len_rw(RWByteAddressBuffer _b, uint _off, uint _stride) { uint _s; _b.GetDimensions(_s); return (_s > _off) ? ((_s - _off) / _stride) : 0u; }\n",
            );
        }
        if mask.contains(HlslBuiltinMask::ATOMIC_COMPARE_EXCHANGE_WEAK) {
            self.out.push_str(
                "struct _rune_atomic_cmp_exch_u32 { uint old_value; bool exchanged; };\n\
                 struct _rune_atomic_cmp_exch_i32 { int old_value; bool exchanged; };\n",
            );
        }
        if has_rw {
            self.write_rw_atomic_helpers(mask);
        }
        let has_div = mask.contains(HlslBuiltinMask::HAS_FN_DIV);
        let has_mod = mask.contains(HlslBuiltinMask::HAS_FN_MOD);
        if has_div || has_mod {
            self.write_int_div_mod_helpers(has_div, has_mod);
        }
        if self.out.len() > start_len {
            self.out.push('\n');
        }
    }

    fn write_bit_helpers(&mut self, mask: HlslBuiltinMask) {
        let clz = mask.contains(HlslBuiltinMask::COUNT_LEADING_ZEROS);
        let ctz = mask.contains(HlslBuiltinMask::COUNT_TRAILING_ZEROS);
        let flb = mask.contains(HlslBuiltinMask::FIRST_LEADING_BIT);
        let ftb = mask.contains(HlslBuiltinMask::FIRST_TRAILING_BIT);
        let ext = mask.contains(HlslBuiltinMask::EXTRACT_BITS);
        let ins = mask.contains(HlslBuiltinMask::INSERT_BITS);
        if !(clz || ctz || flb || ftb || ext || ins) {
            return;
        }
        for w in ["", "2", "3", "4"] {
            let (u, i) = (format!("uint{w}"), format!("int{w}"));
            if clz {
                writeln!(self.out, "{u} _rune_clz({u} x) {{ {u} v = asuint(x); return (v == ({u})0u) ? ({u})32u : (({u})31u - firstbithigh(v)); }}").ok();
                writeln!(self.out, "{i} _rune_clz({i} x) {{ {u} v = asuint(x); return asint((v == ({u})0u) ? ({u})32u : (({u})31u - firstbithigh(v))); }}").ok();
            }
            if ctz {
                writeln!(self.out, "{u} _rune_ctz({u} x) {{ return (x == ({u})0u) ? ({u})32u : firstbitlow(x); }}").ok();
                writeln!(self.out, "{i} _rune_ctz({i} x) {{ {u} v = asuint(x); return asint((v == ({u})0u) ? ({u})32u : firstbitlow(v)); }}").ok();
            }
            if flb {
                writeln!(self.out, "{u} _rune_flb({u} x) {{ return firstbithigh(x); }}").ok();
                writeln!(self.out, "{i} _rune_flb({i} x) {{ return asint(firstbithigh(x)); }}").ok();
            }
            if ftb {
                writeln!(self.out, "{u} _rune_ftb({u} x) {{ return firstbitlow(x); }}").ok();
                writeln!(self.out, "{i} _rune_ftb({i} x) {{ return asint(firstbitlow(x)); }}").ok();
            }
            if ext {
                writeln!(self.out, "{u} _rune_extract_bits({u} e, uint o, uint c) {{ o = min(o, 32u); c = min(c, 32u - o); return (c == 0u) ? ({u})0u : ((e << (32u - (o + c))) >> (32u - c)); }}").ok();
                writeln!(self.out, "{i} _rune_extract_bits({i} e, uint o, uint c) {{ o = min(o, 32u); c = min(c, 32u - o); return (c == 0u) ? ({i})0 : (asint(asuint(e) << (32u - (o + c))) >> (32u - c)); }}").ok();
            }
            if ins {
                writeln!(self.out, "{u} _rune_insert_bits({u} e, {u} n, uint o, uint c) {{ o = min(o, 32u); c = min(c, 32u - o); if (c == 0u) return e; uint m = (0xffffffffu >> (32u - c)) << o; return (e & ~m) | ((n << o) & m); }}").ok();
                writeln!(self.out, "{i} _rune_insert_bits({i} e, {i} n, uint o, uint c) {{ o = min(o, 32u); c = min(c, 32u - o); if (c == 0u) return e; uint m = (0xffffffffu >> (32u - c)) << o; return asint((asuint(e) & ~m) | ((asuint(n) << o) & m)); }}").ok();
            }
        }
    }

    fn write_float_builtin_helpers(&mut self, mask: HlslBuiltinMask) {
        let defs = [
            (HlslBuiltinMask::ACOSH, "_rune_acosh", "log(x + sqrt(x * x - 1.0))"),
            (HlslBuiltinMask::ASINH, "_rune_asinh", "log(x + sqrt(x * x + 1.0))"),
            (HlslBuiltinMask::ATANH, "_rune_atanh", "0.5 * log((1.0 + x) / (1.0 - x))"),
            (HlslBuiltinMask::FWIDTH_COARSE, "_rune_fwidth_coarse", "abs(ddx_coarse(x)) + abs(ddy_coarse(x))"),
            (HlslBuiltinMask::FWIDTH_FINE, "_rune_fwidth_fine", "abs(ddx_fine(x)) + abs(ddy_fine(x))"),
        ];
        for (flag, hlsl, body) in defs {
            if !mask.contains(flag) {
                continue;
            }
            for w in ["", "2", "3", "4"] {
                writeln!(self.out, "float{w} {hlsl}(float{w} x) {{ return {body}; }}").ok();
            }
        }
    }

    fn write_rw_atomic_helpers(&mut self, mask: HlslBuiltinMask) {
        if mask.contains(HlslBuiltinMask::ATOMIC_LOAD) {
            self.out.push_str(
                "uint _rune_rw_atomic_load_u(RWByteAddressBuffer _b, uint _o) { uint _p; _b.InterlockedOr(_o, 0u, _p); return _p; }\n\
                 int _rune_rw_atomic_load_i(RWByteAddressBuffer _b, uint _o) { uint _p; _b.InterlockedOr(_o, 0u, _p); return asint(_p); }\n",
            );
        }
        if mask.contains(HlslBuiltinMask::ATOMIC_STORE) {
            self.out.push_str(
                "void _rune_rw_atomic_store_u(RWByteAddressBuffer _b, uint _o, uint _v) { uint _p; _b.InterlockedExchange(_o, _v, _p); }\n\
                 void _rune_rw_atomic_store_i(RWByteAddressBuffer _b, uint _o, int _v) { uint _p; _b.InterlockedExchange(_o, asuint(_v), _p); }\n",
            );
        }
        let simple = [
            (HlslBuiltinMask::ATOMIC_ADD, "add", "InterlockedAdd", "_v", "asuint(_v)"),
            (HlslBuiltinMask::ATOMIC_SUB, "sub", "InterlockedAdd", "0u - _v", "0u - asuint(_v)"),
            (HlslBuiltinMask::ATOMIC_AND, "and", "InterlockedAnd", "_v", "asuint(_v)"),
            (HlslBuiltinMask::ATOMIC_OR, "or", "InterlockedOr", "_v", "asuint(_v)"),
            (HlslBuiltinMask::ATOMIC_XOR, "xor", "InterlockedXor", "_v", "asuint(_v)"),
            (HlslBuiltinMask::ATOMIC_EXCHANGE, "exchange", "InterlockedExchange", "_v", "asuint(_v)"),
        ];
        for (flag, tag, intr, vu, vi) in simple {
            if mask.contains(flag) {
                writeln!(self.out, "uint _rune_rw_atomic_{tag}_u(RWByteAddressBuffer _b, uint _o, uint _v) {{ uint _p; _b.{intr}(_o, {vu}, _p); return _p; }}").ok();
                writeln!(self.out, "int _rune_rw_atomic_{tag}_i(RWByteAddressBuffer _b, uint _o, int _v) {{ uint _p; _b.{intr}(_o, {vi}, _p); return asint(_p); }}").ok();
            }
        }
        for (flag, tag, intr, cmp) in [
            (HlslBuiltinMask::ATOMIC_MIN, "min", "InterlockedMin", "min"),
            (HlslBuiltinMask::ATOMIC_MAX, "max", "InterlockedMax", "max"),
        ] {
            if mask.contains(flag) {
                writeln!(self.out, "uint _rune_rw_atomic_{tag}_u(RWByteAddressBuffer _b, uint _o, uint _v) {{ uint _p; _b.{intr}(_o, _v, _p); return _p; }}").ok();
                writeln!(self.out, "int _rune_rw_atomic_{tag}_i(RWByteAddressBuffer _b, uint _o, int _v) {{ uint _c = _b.Load(_o); [allow_uav_condition] while (true) {{ uint _p; _b.InterlockedCompareExchange(_o, _c, asuint({cmp}(asint(_c), _v)), _p); if (_p == _c) return asint(_p); _c = _p; }} return 0; }}").ok();
            }
        }
        if mask.contains(HlslBuiltinMask::ATOMIC_COMPARE_EXCHANGE_WEAK) {
            self.out.push_str(
                "_rune_atomic_cmp_exch_u32 _rune_rw_atomic_cmpxchg_u32(RWByteAddressBuffer _b, uint _o, uint _c, uint _v) { uint _p; _b.InterlockedCompareExchange(_o, _c, _v, _p); _rune_atomic_cmp_exch_u32 _r; _r.old_value = _p; _r.exchanged = (_p == _c); return _r; }\n\
                 _rune_atomic_cmp_exch_i32 _rune_rw_atomic_cmpxchg_i32(RWByteAddressBuffer _b, uint _o, int _c, int _v) { uint _p; _b.InterlockedCompareExchange(_o, asuint(_c), asuint(_v), _p); _rune_atomic_cmp_exch_i32 _r; _r.old_value = asint(_p); _r.exchanged = (_r.old_value == _c); return _r; }\n",
            );
        }
    }

    fn write_int_div_mod_helpers(&mut self, has_div: bool, has_mod: bool) {
        for w in ["", "2", "3", "4"] {
            let (i, u) = (format!("int{w}"), format!("uint{w}"));
            let si = format!("((b == ({i})0) || ((a == ({i}){HLSL_I32_MIN}) && (b == ({i})(-1)))) ? ({i})1 : b");
            let su = format!("(b == ({u})0u) ? ({u})1u : b");
            if has_div {
                writeln!(self.out, "{i} _rune_div_int({i} a, {i} b) {{ return a / ({si}); }}").ok();
                writeln!(self.out, "{u} _rune_div_uint({u} a, {u} b) {{ return a / ({su}); }}").ok();
            }
            if has_mod {
                writeln!(self.out, "{i} _rune_mod_int({i} a, {i} b) {{ return a % ({si}); }}").ok();
                writeln!(self.out, "{u} _rune_mod_uint({u} a, {u} b) {{ return a % ({su}); }}").ok();
            }
        }
    }

    fn resolve_place_type(&self, expr: &Expr) -> Option<Type> {
        match expr {
            Expr::Unary { op: UnOp::AddrOf | UnOp::Deref, expr } => self.resolve_place_type(expr),
            Expr::Ident(n) => {
                if let Some(PtrTarget::RawStorage(raw)) = self.ptr_lets.get(n) {
                    return Some(raw.ty.clone());
                }
                if self.ptr_lets.contains_key(n) {
                    if let Some(lt) = self.locals.get(n) {
                        return match lt.as_str() {
                            "int" => Some(Type::Atomic(Scalar::I32)),
                            "uint" => Some(Type::Atomic(Scalar::U32)),
                            _ => self.raw_struct_name(lt).map(|sn| Type::Struct(sn.to_owned())),
                        };
                    }
                    if let Some(elem) = self.local_array_elems.get(n) {
                        let base = elem.split('[').next().unwrap_or(elem);
                        let mut ty = match base {
                            "int" => Type::Atomic(Scalar::I32),
                            "uint" => Type::Atomic(Scalar::U32),
                            _ => Type::Struct(self.raw_struct_name(base)?.to_owned()),
                        };
                        for _ in 0..=elem.bytes().filter(|&b| b == b'[').count() {
                            ty = Type::Array { elem: Box::new(ty), len: None, stride: 4 };
                        }
                        return Some(ty);
                    }
                    return None;
                }
                if self.locals.contains_key(n) || self.local_array_elems.contains_key(n) {
                    return None;
                }
                self.module.globals().iter().find(|g| g.name == *n).map(|g| g.ty.clone())
            }
            Expr::Member { base, field } => {
                let Type::Struct(sn) = self.resolve_place_type(base)? else { return None };
                self.module.struct_layout(&sn)?.fields.iter().find(|f| f.name == *field).map(|f| f.ty.clone())
            }
            Expr::Index { base, .. } => {
                let Type::Array { elem, .. } = self.resolve_place_type(base)? else { return None };
                Some(*elem)
            }
            _ => None,
        }
    }

    pub(super) fn atomic_arg_is_signed(&self, expr: Option<&Expr>) -> bool {
        matches!(expr.and_then(|e| self.resolve_place_type(e)), Some(Type::Atomic(Scalar::I32)))
    }

    /// Lowers `arrayLength` and `atomic*` before eager argument emission so place operands and
    /// their index sub-expressions are never evaluated twice.
    pub(super) fn emit_hlsl_place_builtin_call(&self, callee: &str, args: &[Expr]) -> Option<String> {
        if callee == "arrayLength" && args.len() == 1 {
            let (buf, is_rw, off, stride, len) = self.resolve_raw_storage_array_info(&args[0])?;
            return Some(match len {
                Some(n) => format!("{n}u"),
                None => format!("_rune_array_len_{}({buf}, {off}, {stride}u)", if is_rw { "rw" } else { "ro" }),
            });
        }
        let expected = match callee {
            "atomicLoad" => 1,
            "atomicStore" | "atomicAdd" | "atomicSub" | "atomicMin" | "atomicMax"
            | "atomicAnd" | "atomicOr" | "atomicXor" | "atomicExchange" => 2,
            "atomicCompareExchangeWeak" => 3,
            _ => return None,
        };
        if args.len() != expected {
            return None;
        }
        if let Some((buf, is_rw, off, scalar)) = self.resolve_raw_storage_atomic_place(&args[0]) {
            let signed = scalar == Scalar::I32;
            if !is_rw && callee == "atomicLoad" {
                return Some(if signed { format!("asint({buf}.Load({off}))") } else { format!("{buf}.Load({off})") });
            }
            let (sfx, ty) = if signed { ("i", "int") } else { ("u", "uint") };
            if callee == "atomicLoad" {
                return Some(format!("_rune_rw_atomic_load_{sfx}({buf}, {off})"));
            }
            if callee == "atomicCompareExchangeWeak" {
                let c = self.emit_expr(&args[1]);
                let v = self.emit_expr(&args[2]);
                let tag = if signed { "i32" } else { "u32" };
                return Some(format!(
                    "_rune_rw_atomic_cmpxchg_{tag}({buf}, {off}, ({ty})({c}), ({ty})({v}))"
                ));
            }
            let tag = match callee {
                "atomicStore" => "store",
                "atomicAdd" => "add",
                "atomicSub" => "sub",
                "atomicMin" => "min",
                "atomicMax" => "max",
                "atomicAnd" => "and",
                "atomicOr" => "or",
                "atomicXor" => "xor",
                _ => "exchange",
            };
            let v = self.emit_expr(&args[1]);
            return Some(format!("_rune_rw_atomic_{tag}_{sfx}({buf}, {off}, ({ty})({v}))"));
        }
        let signed = self.atomic_arg_is_signed(Some(&args[0]));
        let ty = if signed { "int" } else { "uint" };
        let place = self.emit_expr(unwrap_addr_of(&args[0]));
        let tmp = self.alloc_temp("_rune_at");
        if callee == "atomicLoad" {
            let zero = if signed { "0" } else { "0u" };
            self.hoisted_stmts.borrow_mut().push(format!("{ty} {tmp}; InterlockedOr({place}, {zero}, {tmp});"));
            return Some(tmp);
        }
        if callee == "atomicCompareExchangeWeak" {
            let cmp = self.emit_expr(&args[1]);
            let val = self.emit_expr(&args[2]);
            let st = if signed { "_rune_atomic_cmp_exch_i32" } else { "_rune_atomic_cmp_exch_u32" };
            let cmp_tmp = self.alloc_temp("_rune_ac");
            let res_tmp = self.alloc_temp("_rune_ar");
            self.hoisted_stmts.borrow_mut().push(format!(
                "{ty} {cmp_tmp} = ({ty})({cmp}); {ty} {tmp}; InterlockedCompareExchange({place}, {cmp_tmp}, ({ty})({val}), {tmp}); {st} {res_tmp}; {res_tmp}.old_value = {tmp}; {res_tmp}.exchanged = ({tmp} == {cmp_tmp});"
            ));
            return Some(res_tmp);
        }
        let v = self.emit_expr(&args[1]);
        if callee == "atomicStore" {
            self.hoisted_stmts.borrow_mut().push(format!("{ty} {tmp}; InterlockedExchange({place}, ({ty})({v}), {tmp});"));
            return Some(String::new());
        }
        if callee == "atomicSub" {
            let neg = if signed { format!("asint(0u - asuint((int)({v})))") } else { format!("(0u - (uint)({v}))") };
            self.hoisted_stmts.borrow_mut().push(format!("{ty} {tmp}; InterlockedAdd({place}, {neg}, {tmp});"));
            return Some(tmp);
        }
        let intr = match callee {
            "atomicAdd" => "InterlockedAdd",
            "atomicMin" => "InterlockedMin",
            "atomicMax" => "InterlockedMax",
            "atomicAnd" => "InterlockedAnd",
            "atomicOr" => "InterlockedOr",
            "atomicXor" => "InterlockedXor",
            _ => "InterlockedExchange",
        };
        self.hoisted_stmts.borrow_mut().push(format!("{ty} {tmp}; {intr}({place}, ({ty})({v}), {tmp});"));
        Some(tmp)
    }

    fn typed_int_arg(&self, arg: &Expr, emitted: &str) -> String {
        if is_abstract_literal(arg) {
            format!("({})({emitted})", self.infer_hlsl_expr_type(arg))
        } else {
            emitted.to_owned()
        }
    }

    fn typed_float_arg(&self, arg: &Expr, emitted: &str) -> String {
        if is_abstract_literal(arg) && self.infer_hlsl_expr_type(arg) == "int" {
            format!("(float)({emitted})")
        } else {
            emitted.to_owned()
        }
    }

    pub(super) fn emit_hlsl_builtin_call(
        &self,
        callee: &str,
        args: &[Expr],
        a: &[String],
    ) -> Option<String> {
        if let Some(tex) = self.emit_hlsl_texture_call(callee, args, a) {
            return Some(tex);
        }
        Some(match callee {
            "textureStore" if a.len() >= 3 => format!("{}[{}] = {}", a[0], a[1], a[2]),
            "select" if a.len() == 3 => format!("(({}) ? ({}) : ({}))", a[2], a[1], a[0]),
            "mix" if a.len() == 3 => format!("lerp({}, {}, {})", a[0], a[1], a[2]),
            "fma" if a.len() == 3 => format!("mad({}, {}, {})", a[0], a[1], a[2]),
            "faceForward" if a.len() == 3 => format!("faceforward({}, {}, {})", a[0], a[1], a[2]),
            "fract" if a.len() == 1 => format!("frac({})", a[0]),
            "inverseSqrt" if a.len() == 1 => format!("rsqrt({})", a[0]),
            "quantizeToF16" if a.len() == 1 => format!("f16tof32(f32tof16({}))", a[0]),
            "sign" if a.len() == 1 => format!("_rune_sign({})", a[0]),
            "dpdx" if a.len() == 1 => format!("ddx({})", a[0]),
            "dpdxCoarse" if a.len() == 1 => format!("ddx_coarse({})", a[0]),
            "dpdxFine" if a.len() == 1 => format!("ddx_fine({})", a[0]),
            "dpdy" if a.len() == 1 => format!("ddy({})", a[0]),
            "dpdyCoarse" if a.len() == 1 => format!("ddy_coarse({})", a[0]),
            "dpdyFine" if a.len() == 1 => format!("ddy_fine({})", a[0]),
            "fwidthCoarse" if a.len() == 1 => format!("_rune_fwidth_coarse({})", self.typed_float_arg(&args[0], &a[0])),
            "fwidthFine" if a.len() == 1 => format!("_rune_fwidth_fine({})", self.typed_float_arg(&args[0], &a[0])),
            "acosh" if a.len() == 1 => format!("_rune_acosh({})", self.typed_float_arg(&args[0], &a[0])),
            "asinh" if a.len() == 1 => format!("_rune_asinh({})", self.typed_float_arg(&args[0], &a[0])),
            "atanh" if a.len() == 1 => format!("_rune_atanh({})", self.typed_float_arg(&args[0], &a[0])),
            "countOneBits" if a.len() == 1 => format!("countbits({})", a[0]),
            "reverseBits" if a.len() == 1 => format!("reversebits({})", a[0]),
            "countLeadingZeros" if a.len() == 1 => format!("_rune_clz({})", self.typed_int_arg(&args[0], &a[0])),
            "countTrailingZeros" if a.len() == 1 => format!("_rune_ctz({})", self.typed_int_arg(&args[0], &a[0])),
            "firstLeadingBit" if a.len() == 1 => format!("_rune_flb({})", self.typed_int_arg(&args[0], &a[0])),
            "firstTrailingBit" if a.len() == 1 => format!("_rune_ftb({})", self.typed_int_arg(&args[0], &a[0])),
            "extractBits" if a.len() == 3 => format!(
                "_rune_extract_bits({}, (uint)({}), (uint)({}))",
                self.typed_int_arg(&args[0], &a[0]),
                a[1],
                a[2]
            ),
            "insertBits" if a.len() == 4 => {
                let ty = self.infer_hlsl_expr_type(&args[0]);
                format!(
                    "_rune_insert_bits({}, ({ty})({}), (uint)({}), (uint)({}))",
                    self.typed_int_arg(&args[0], &a[0]),
                    a[1],
                    a[2],
                    a[3]
                )
            }
            "unpack2x16float" if a.len() == 1 => format!("_rune_unpack2x16float({})", a[0]),
            "unpack2x16unorm" if a.len() == 1 => format!("_rune_unpack2x16unorm({})", a[0]),
            "unpack2x16snorm" if a.len() == 1 => format!("_rune_unpack2x16snorm({})", a[0]),
            "unpack4x8unorm" if a.len() == 1 => format!("_rune_unpack4x8unorm({})", a[0]),
            "unpack4x8snorm" if a.len() == 1 => format!("_rune_unpack4x8snorm({})", a[0]),
            "pack2x16float" if a.len() == 1 => format!("_rune_pack2x16float({})", a[0]),
            "pack2x16unorm" if a.len() == 1 => format!("_rune_pack2x16unorm({})", a[0]),
            "pack2x16snorm" if a.len() == 1 => format!("_rune_pack2x16snorm({})", a[0]),
            "pack4x8unorm" if a.len() == 1 => format!("_rune_pack4x8unorm({})", a[0]),
            "pack4x8snorm" if a.len() == 1 => format!("_rune_pack4x8snorm({})", a[0]),
            "workgroupBarrier" => "GroupMemoryBarrierWithGroupSync()".to_owned(),
            "storageBarrier" | "textureBarrier" => "DeviceMemoryBarrierWithGroupSync()".to_owned(),
            _ => return None,
        })
    }

    pub(super) fn emit_expr(&self, expr: &Expr) -> String {
        match expr {
            Expr::Lit(Literal::Bool(b)) => if *b { "true" } else { "false" }.to_owned(),
            Expr::Lit(Literal::Int(v, Some('u'))) => format!("{}u", *v as u32),
            Expr::Lit(Literal::Int(v, _)) if *v == i64::from(i32::MIN) => HLSL_I32_MIN.to_owned(),
            Expr::Lit(Literal::Int(v, _)) => format!("{v}"),
            Expr::Lit(Literal::Float(v, _)) => format_hlsl_f32(*v),
            Expr::Ident(name) => match self.ptr_lets.get(name) {
                Some(PtrTarget::Lvalue(lv)) => lv.clone(),
                Some(PtrTarget::RawStorage(raw)) => {
                    if matches!(raw.ty, Type::Array { .. }) {
                        raw.buf.clone()
                    } else {
                        raw_load_expr(&raw.buf, &raw.off, &raw.ty, raw.is_rw)
                    }
                }
                None => self
                    .try_emit_raw_storage_ident_load(name)
                    .unwrap_or_else(|| self.emit_local_ident(name)),
            },
            Expr::Unary { op, expr } => match op {
                UnOp::AddrOf | UnOp::Deref => self.emit_expr(expr),
                UnOp::Neg
                    if matches!(**expr, Expr::Lit(Literal::Int(0x8000_0000, None | Some('i')))) =>
                {
                    HLSL_I32_MIN.to_owned()
                }
                UnOp::Neg => format!("(-{})", self.emit_expr(expr)),
                UnOp::Not => format!("(!{})", self.emit_expr(expr)),
                UnOp::BitNot => format!("(~{})", self.emit_expr(expr)),
            },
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
                if self.is_binding_array_expr(base) && !matches!(index.as_ref(), Expr::Lit(_)) {
                    return format!("{}[NonUniformResourceIndex({})]", self.emit_expr(base), self.emit_expr(index));
                }
                format!("{}[{}]", self.emit_expr(base), self.emit_expr(index))
            }
            Expr::Call { callee, template_args, args } => {
                self.emit_call(callee, template_args, args)
            }
        }
    }

    fn resolve_array_ctor_dims<'b>(
        &self,
        mut template_args: &'b [TemplateArg],
        mut args: &'b [Expr],
    ) -> Option<(String, String)> {
        let mut dims = String::new();
        loop {
            let len = self
                .eval_array_len_arg(template_args.get(1))
                .or_else(|| (!args.is_empty()).then_some(args.len() as u32))?;
            write!(dims, "[{len}]").ok();
            match template_args.first() {
                Some(TemplateArg::Type(t)) => {
                    if let Some((b, d, _)) = self.resolve_hlsl_type_array_dims(t) {
                        dims.push_str(&d);
                        return Some((b, dims));
                    }
                    if self.is_array_decl(Some(t), None) {
                        return None;
                    }
                    return Some((self.hlsl_type_expr(t), dims));
                }
                _ => match args.first() {
                    Some(Expr::Call { callee, template_args: ta, args: ia })
                        if callee == "array" =>
                    {
                        template_args = ta.as_slice();
                        args = ia.as_slice();
                    }
                    Some(Expr::Call { callee, .. })
                        if matches!(self.module.aliases.get(callee), Some(Type::Array { .. })) =>
                    {
                        let (b, d, _) =
                            self.resolve_hlsl_type_array_dims(&TypeExpr::Named(callee.clone()))?;
                        dims.push_str(&d);
                        return Some((b, dims));
                    }
                    Some(e) => {
                        let ty = self.infer_hlsl_expr_type(e);
                        if let Some((base, rest)) = ty.split_once('[') {
                            dims.push('[');
                            dims.push_str(rest);
                            return Some((base.to_owned(), dims));
                        }
                        return Some((ty, dims));
                    }
                    None => return Some(("float".to_owned(), dims)),
                },
            }
        }
    }

    fn emit_call(&self, callee: &str, template_args: &[TemplateArg], args: &[Expr]) -> String {
        if let Some(early) = self.emit_hlsl_place_builtin_call(callee, args) {
            return early;
        }
        if let Some(call) = self.try_emit_user_inout_call(callee, args) {
            return call;
        }
        let a: Vec<String> = args.iter().map(|e| self.emit_expr(e)).collect();
        if let Some(builtin) = self.emit_hlsl_builtin_call(callee, args, &a) {
            return builtin;
        }
        if callee == "bitcast" && a.len() == 1 {
            let target = match template_args.first() {
                Some(TemplateArg::Type(t)) => self.hlsl_type_expr(t),
                _ => "float".to_owned(),
            };
            return match target.as_str() {
                "float" | "float2" | "float3" | "float4" => format!("asfloat({})", a[0]),
                "uint" | "uint2" | "uint3" | "uint4" => format!("asuint({})", a[0]),
                "int" | "int2" | "int3" | "int4" => format!("asint({})", a[0]),
                _ => format!("({target})({})", a[0]),
            };
        }
        if self.struct_names.contains(callee) {
            let sid = hlsl_ident(callee);
            return if a.is_empty() {
                format!("(({sid})0)")
            } else {
                format!("_ctor_{sid}({})", a.join(", "))
            };
        }
        if callee == "array"
            || matches!(self.module.aliases.get(callee), Some(Type::Array { .. }))
        {
            let spec = if callee == "array" {
                self.resolve_array_ctor_dims(template_args, args)
            } else {
                self.resolve_hlsl_type_array_dims(&TypeExpr::Named(callee.to_owned()))
                    .map(|(b, d, _)| (b, d))
            };
            if let Some((base_ty, dims)) = spec {
                let init = if a.is_empty() {
                    format!("({base_ty}{dims})0")
                } else {
                    format!("{{ {} }}", a.join(", "))
                };
                if !self.in_function_body {
                    return init;
                }
                let tmp = self.alloc_temp("_rune_arr");
                self.hoisted_stmts.borrow_mut().push(format!("{base_ty} {tmp}{dims} = {init};"));
                return tmp;
            }
        }
        if let Some(hlsl_ty) = self.hlsl_ctor_name(callee, template_args, args) {
            if a.is_empty() {
                return format!("(({hlsl_ty})0)");
            }
            if matches!(self.module.aliases.get(callee), Some(Type::Struct(_))) {
                return format!("_ctor_{hlsl_ty}({})", a.join(", "));
            }
            if a.len() == 1 {
                return format!("(({hlsl_ty})({}))", a[0]);
            }
            return format!("{hlsl_ty}({})", a.join(", "));
        }
        format!("{}({})", hlsl_ident(callee), a.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{BinOp, ConstDecl, FnDecl, Stmt};
    use crate::lexer::Span;

    #[test]
    fn hlsl_builtin_mask_bits_are_unique_and_scoped() {
        let mut combined = 0u64;
        for bit in [
            HlslBuiltinMask::SIGN,
            HlslBuiltinMask::UNPACK_2X16_FLOAT,
            HlslBuiltinMask::UNPACK_2X16_UNORM,
            HlslBuiltinMask::UNPACK_2X16_SNORM,
            HlslBuiltinMask::UNPACK_4X8_UNORM,
            HlslBuiltinMask::UNPACK_4X8_SNORM,
            HlslBuiltinMask::PACK_2X16_FLOAT,
            HlslBuiltinMask::PACK_2X16_UNORM,
            HlslBuiltinMask::PACK_2X16_SNORM,
            HlslBuiltinMask::PACK_4X8_UNORM,
            HlslBuiltinMask::PACK_4X8_SNORM,
            HlslBuiltinMask::ARRAY_LENGTH,
            HlslBuiltinMask::ATOMIC_COMPARE_EXCHANGE_WEAK,
            HlslBuiltinMask::COUNT_LEADING_ZEROS,
            HlslBuiltinMask::COUNT_TRAILING_ZEROS,
            HlslBuiltinMask::FIRST_LEADING_BIT,
            HlslBuiltinMask::FIRST_TRAILING_BIT,
            HlslBuiltinMask::EXTRACT_BITS,
            HlslBuiltinMask::INSERT_BITS,
            HlslBuiltinMask::ACOSH,
            HlslBuiltinMask::ASINH,
            HlslBuiltinMask::ATANH,
            HlslBuiltinMask::FWIDTH_COARSE,
            HlslBuiltinMask::FWIDTH_FINE,
            HlslBuiltinMask::ATOMIC_LOAD,
            HlslBuiltinMask::ATOMIC_STORE,
            HlslBuiltinMask::ATOMIC_ADD,
            HlslBuiltinMask::ATOMIC_SUB,
            HlslBuiltinMask::ATOMIC_AND,
            HlslBuiltinMask::ATOMIC_OR,
            HlslBuiltinMask::ATOMIC_XOR,
            HlslBuiltinMask::ATOMIC_EXCHANGE,
            HlslBuiltinMask::ATOMIC_MIN,
            HlslBuiltinMask::ATOMIC_MAX,
            HlslBuiltinMask::TEXTURE_DIMENSIONS,
            HlslBuiltinMask::TEXTURE_NUM_LAYERS,
            HlslBuiltinMask::TEXTURE_NUM_LEVELS,
            HlslBuiltinMask::TEXTURE_NUM_SAMPLES,
            HlslBuiltinMask::HAS_FN_DIV,
            HlslBuiltinMask::HAS_FN_MOD,
        ] {
            assert_eq!(bit.0.count_ones(), 1);
            assert_eq!(combined & bit.0, 0);
            combined |= bit.0;
        }
        assert_eq!(combined.count_ones(), 40);
        assert_eq!(
            combined,
            HlslBuiltinMask::BASE_BUILTIN_CALLS.0
                | HlslBuiltinMask::RW_ATOMIC_CALLS.0
                | HlslBuiltinMask::TEXTURE_DIM_CALLS.0
                | HlslBuiltinMask::HAS_FN_DIV.0
                | HlslBuiltinMask::HAS_FN_MOD.0,
        );
        assert_eq!(hlsl_builtin_bit("unknown"), 0);

        let span = Span::default();
        let call = |name: &str| Expr::Call {
            callee: name.to_owned(),
            template_args: Vec::new(),
            args: Vec::new(),
        };
        let module = Module {
            consts: vec![ConstDecl {
                name: "C".to_owned(),
                ty: None,
                init: Expr::Binary {
                    op: BinOp::Div,
                    left: Box::new(call("sign")),
                    right: Box::new(call("textureDimensions")),
                },
                span,
            }],
            functions: vec![FnDecl {
                attrs: Vec::new(),
                name: "f".to_owned(),
                params: Vec::new(),
                return_attrs: Vec::new(),
                return_ty: None,
                body: vec![
                    Stmt::Expr(call("atomicLoad")),
                    Stmt::Expr(call("atomicCompareExchangeWeak")),
                ],
                span,
            }],
            ..Default::default()
        };
        assert_eq!(scan_hlsl_builtins(&module, HlslBuiltinMask::default()), HlslBuiltinMask::default());
        let base_target = HlslBuiltinMask::BASE_BUILTIN_CALLS
            .union(HlslBuiltinMask::HAS_FN_DIV)
            .union(HlslBuiltinMask::HAS_FN_MOD);
        let base = scan_hlsl_builtins(&module, base_target);
        assert!(base.contains(HlslBuiltinMask::SIGN));
        assert!(base.contains(HlslBuiltinMask::ATOMIC_COMPARE_EXCHANGE_WEAK));
        assert!(!base.contains(HlslBuiltinMask::ATOMIC_LOAD));
        assert!(!base.contains(HlslBuiltinMask::TEXTURE_DIMENSIONS));
        assert!(!base.contains(HlslBuiltinMask::HAS_FN_DIV));

        let with_rw = scan_hlsl_builtins(&module, base_target.union(HlslBuiltinMask::RW_ATOMIC_CALLS));
        assert!(with_rw.contains(HlslBuiltinMask::ATOMIC_LOAD));

        let tex = scan_hlsl_builtins(&module, HlslBuiltinMask::TEXTURE_DIM_CALLS);
        assert!(tex.contains(HlslBuiltinMask::TEXTURE_DIMENSIONS));
        assert!(!tex.contains(HlslBuiltinMask::SIGN));
    }
}
