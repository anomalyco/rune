//! Content-addressed element-shader specifications, readiness/pending states, and layer/shader
//! ABI constants shared between `rune-paint`, `rune-render`, and `rune` without pulling GPU or
//! rendering backends into element layers.

#![forbid(unsafe_code)]

use std::mem::size_of;

/// Maximum `(position, alpha)` stops supported by a linear alpha mask.
pub const MAX_MASK_STOPS: usize = 16;

/// Maximum total smear displacement magnitude in device pixels.
pub const MAX_MOTION_BLUR_RADIUS: f32 = 128.0;

/// Maximum number of `f32` uniform scalars a custom element shader can receive (16 `vec4<f32>`
/// slots = 256 bytes).
pub const MAX_SHADER_UNIFORM_FLOATS: usize = 64;

/// Maximum size in bytes of caller uniform data passed to a custom element shader (256 bytes).
pub const MAX_SHADER_UNIFORM_BYTES: usize = MAX_SHADER_UNIFORM_FLOATS * 4;

/// Maximum number of auxiliary `Pixels` texture inputs an `ElementShader` can bind
/// (`t_tex0`..`t_tex3`, `@group(0) @binding(3..=6)`).
pub const MAX_SHADER_TEXTURES: usize = 4;

/// Content-addressed WGSL fragment shader specification for `ElementShader`.
///
/// Construct once (for example from `include_str!("effect.wgsl")`) and clone cheaply across
/// frames. The GPU pipeline cache keys on [`Self::content_hash`], so distinct clones or freshly
/// constructed specs with identical WGSL source and entry point share the same compiled pipeline.
#[derive(Clone, Debug)]
pub struct ShaderSpec {
    source: std::sync::Arc<str>,
    entry_point: std::sync::Arc<str>,
    hash: u64,
}

impl ShaderSpec {
    /// Creates a shader specification from WGSL fragment source using the default `"fs_main"`
    /// entry point.
    pub fn new(source: impl Into<std::sync::Arc<str>>) -> Self {
        Self::with_entry_point(source, "fs_main")
    }

    /// Creates a shader specification from WGSL fragment source and a custom fragment entry point
    /// name.
    pub fn with_entry_point(
        source: impl Into<std::sync::Arc<str>>,
        entry_point: impl Into<std::sync::Arc<str>>,
    ) -> Self {
        let source: std::sync::Arc<str> = source.into();
        let entry_point: std::sync::Arc<str> = entry_point.into();
        let hash = hash_shader_spec(&source, &entry_point);
        Self {
            source,
            entry_point,
            hash,
        }
    }

    /// WGSL fragment shader source supplied by the caller (appended after Rune's prelude).
    #[inline]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Fragment entry point function name (defaults to `"fs_main"`).
    #[inline]
    pub fn entry_point(&self) -> &str {
        &self.entry_point
    }

    /// Content hash derived from the shader source and entry point name.
    #[inline]
    pub fn content_hash(&self) -> u64 {
        self.hash
    }
}

impl PartialEq for ShaderSpec {
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash
            && (std::sync::Arc::ptr_eq(&self.entry_point, &other.entry_point)
                || self.entry_point == other.entry_point)
            && (std::sync::Arc::ptr_eq(&self.source, &other.source) || self.source == other.source)
    }
}

impl Eq for ShaderSpec {}

impl std::hash::Hash for ShaderSpec {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.hash.hash(state);
    }
}

impl From<&str> for ShaderSpec {
    fn from(source: &str) -> Self {
        Self::new(source)
    }
}

impl From<String> for ShaderSpec {
    fn from(source: String) -> Self {
        Self::new(source)
    }
}

impl From<std::sync::Arc<str>> for ShaderSpec {
    fn from(source: std::sync::Arc<str>) -> Self {
        Self::new(source)
    }
}

impl From<&ShaderSpec> for ShaderSpec {
    fn from(spec: &ShaderSpec) -> Self {
        spec.clone()
    }
}

fn hash_shader_spec(source: &str, entry_point: &str) -> u64 {
    let mut hasher = rune_core::blake3::Hasher::new();
    hasher.update(b"rune-element-shader-v1\0");
    hasher.update(entry_point.as_bytes());
    hasher.update(b"\0");
    hasher.update(source.as_bytes());
    let digest = hasher.finalize();
    // `as_bytes()` is `&[u8; 32]`, so this pattern is irrefutable: no slice length check or panic path.
    let &[b0, b1, b2, b3, b4, b5, b6, b7, ..] = digest.as_bytes();
    u64::from_le_bytes([b0, b1, b2, b3, b4, b5, b6, b7])
}

/// WGSL prelude prepended before every caller-supplied element fragment shader.
#[cfg(not(target_arch = "wasm32"))]
pub const ELEMENT_SHADER_PRELUDE_WGSL: &str = r#"
struct RuneShaderTex {
    atlas_uv: vec4<f32>,
    place_rect: vec4<f32>,
    size: vec2<f32>,
    flags: u32,
    _pad: u32,
};

struct RuneShaderUniforms {
    size: vec2<f32>,
    pixel_size: vec2<f32>,
    layer_offset: vec2<f32>,
    layer_size: vec2<f32>,
    scale: f32,
    time: f32,
    param_count: u32,
    srgb_blend: u32,
    params: array<vec4<f32>, 16>,
    tex: array<RuneShaderTex, 4>,
};

struct RuneShaderIn {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@group(0) @binding(0) var t_src: texture_2d<f32>;
@group(0) @binding(1) var s_src: sampler;
@group(0) @binding(2) var<uniform> u_rune: RuneShaderUniforms;
@group(0) @binding(3) var t_tex0: texture_2d<f32>;
@group(0) @binding(4) var t_tex1: texture_2d<f32>;
@group(0) @binding(5) var t_tex2: texture_2d<f32>;
@group(0) @binding(6) var t_tex3: texture_2d<f32>;

@vertex
fn rune_vs_main(@builtin(vertex_index) vi: u32) -> RuneShaderIn {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    let layer_uv = vec2<f32>(x, 1.0 - y);
    let el_px = layer_uv * u_rune.layer_size + u_rune.layer_offset;
    let safe_size = max(u_rune.pixel_size, vec2<f32>(1.0));
    var out: RuneShaderIn;
    out.pos = vec4<f32>(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
    out.uv = el_px / safe_size;
    return out;
}

fn rune_src_uv(uv: vec2<f32>) -> vec2<f32> {
    let tex_px = uv * u_rune.pixel_size - u_rune.layer_offset;
    let max_px = max(u_rune.layer_size - vec2<f32>(0.5), vec2<f32>(0.5));
    let clamped = clamp(tex_px, vec2<f32>(0.5), max_px);
    return clamped / vec2<f32>(textureDimensions(t_src));
}

fn rune_sample(uv: vec2<f32>) -> vec4<f32> {
    let tex_px = uv * u_rune.pixel_size - u_rune.layer_offset;
    if (tex_px.x < 0.0 || tex_px.y < 0.0 || tex_px.x > u_rune.layer_size.x || tex_px.y > u_rune.layer_size.y) {
        return vec4<f32>(0.0);
    }
    return textureSampleLevel(t_src, s_src, rune_src_uv(uv), 0.0);
}

fn rune_linear_to_srgb(x: vec3<f32>) -> vec3<f32> {
    let v = clamp(x, vec3<f32>(0.0), vec3<f32>(1.0));
    var res = 1.055 * pow(v, vec3<f32>(1.0 / 2.4)) - 0.055;
    if (v.x <= 0.0031308) { res.x = v.x * 12.92; }
    if (v.y <= 0.0031308) { res.y = v.y * 12.92; }
    if (v.z <= 0.0031308) { res.z = v.z * 12.92; }
    return res;
}

fn rune_srgb_to_linear(x: vec3<f32>) -> vec3<f32> {
    let v = clamp(x, vec3<f32>(0.0), vec3<f32>(1.0));
    var res = pow((v + 0.055) / 1.055, vec3<f32>(2.4));
    if (v.x <= 0.04045) { res.x = v.x / 12.92; }
    if (v.y <= 0.04045) { res.y = v.y / 12.92; }
    if (v.z <= 0.04045) { res.z = v.z / 12.92; }
    return res;
}

fn rune_to_srgb(c: vec4<f32>) -> vec4<f32> {
    if (c.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    let straight = c.rgb / c.a;
    if (u_rune.srgb_blend != 0u) {
        return vec4<f32>(straight, c.a);
    }
    return vec4<f32>(rune_linear_to_srgb(straight), c.a);
}

fn rune_from_srgb(c: vec4<f32>) -> vec4<f32> {
    let a = clamp(c.a, 0.0, 1.0);
    if (u_rune.srgb_blend != 0u) {
        return vec4<f32>(clamp(c.rgb, vec3<f32>(0.0), vec3<f32>(1.0)) * a, a);
    }
    return vec4<f32>(rune_srgb_to_linear(c.rgb) * a, a);
}

fn rune_sample_srgb(uv: vec2<f32>) -> vec4<f32> {
    return rune_to_srgb(rune_sample(uv));
}

fn rune_p3_to_srgb_linear(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        1.2249402 * c.r - 0.22494018 * c.g,
        -0.042056955 * c.r + 1.042057 * c.g,
        -0.019637555 * c.r - 0.07863605 * c.g + 1.0982736 * c.b,
    );
}

fn rune_tex_convert(c: vec4<f32>, premultiplied: bool, display_p3: bool) -> vec4<f32> {
    if (u_rune.srgb_blend != 0u) {
        if (c.a <= 0.0) {
            return vec4<f32>(0.0);
        }
        let lin = select(c.rgb, c.rgb / c.a, premultiplied && c.a < 1.0);
        let srgb_lin = select(lin, rune_p3_to_srgb_linear(lin), display_p3);
        return vec4<f32>(rune_linear_to_srgb(srgb_lin) * c.a, c.a);
    }
    if (premultiplied) {
        return c;
    }
    return vec4<f32>(c.rgb * c.a, c.a);
}

fn rune_tex_sample(tex: texture_2d<f32>, slot: RuneShaderTex, uv: vec2<f32>) -> vec4<f32> {
    if (slot.atlas_uv.z <= 0.0 || slot.atlas_uv.w <= 0.0 || slot.place_rect.z <= 0.0 || slot.place_rect.w <= 0.0) {
        return vec4<f32>(0.0);
    }
    let local_px = uv * u_rune.pixel_size - slot.place_rect.xy;
    if (local_px.x < 0.0 || local_px.y < 0.0 || local_px.x > slot.place_rect.z || local_px.y > slot.place_rect.w) {
        return vec4<f32>(0.0);
    }
    let premultiplied = (slot.flags & 1u) != 0u;
    let nearest = (slot.flags & 4u) != 0u;
    let display_p3 = (slot.flags & 8u) != 0u;
    let srgb_blend = u_rune.srgb_blend != 0u;
    let lo = vec2<i32>(slot.atlas_uv.xy);
    let hi = max(lo + vec2<i32>(slot.atlas_uv.zw) - vec2<i32>(1), lo);
    let uv_pos = local_px * slot.atlas_uv.zw / slot.place_rect.zw;
    var c: vec4<f32>;
    if (nearest) {
        let t = clamp(lo + vec2<i32>(floor(uv_pos)), lo, hi);
        c = rune_tex_convert(textureLoad(tex, t, 0), premultiplied, display_p3);
    } else if (premultiplied && !srgb_blend) {
        let tex_dim = vec2<f32>(textureDimensions(tex, 0));
        let lo_f = vec2<f32>(lo);
        let hi_f = vec2<f32>(hi);
        let sample_uv = clamp(lo_f + uv_pos, lo_f + vec2<f32>(0.5), hi_f + vec2<f32>(0.5)) / tex_dim;
        c = textureSampleLevel(tex, s_src, sample_uv, 0.0);
    } else {
        let local = uv_pos - vec2<f32>(0.5);
        let base = floor(local);
        let f = local - base;
        let t0 = clamp(lo + vec2<i32>(base), lo, hi);
        let t1 = clamp(lo + vec2<i32>(base) + vec2<i32>(1, 1), lo, hi);
        let c00 = rune_tex_convert(textureLoad(tex, t0, 0), premultiplied, display_p3);
        let c10 = rune_tex_convert(textureLoad(tex, vec2<i32>(t1.x, t0.y), 0), premultiplied, display_p3);
        let c01 = rune_tex_convert(textureLoad(tex, vec2<i32>(t0.x, t1.y), 0), premultiplied, display_p3);
        let c11 = rune_tex_convert(textureLoad(tex, t1, 0), premultiplied, display_p3);
        c = mix(mix(c00, c10, f.x), mix(c01, c11, f.x), f.y);
    }
    if (display_p3 && !srgb_blend) {
        c = vec4<f32>(rune_p3_to_srgb_linear(c.rgb), c.a);
    }
    return c;
}

fn rune_tex0(uv: vec2<f32>) -> vec4<f32> { return rune_tex_sample(t_tex0, u_rune.tex[0], uv); }
fn rune_tex1(uv: vec2<f32>) -> vec4<f32> { return rune_tex_sample(t_tex1, u_rune.tex[1], uv); }
fn rune_tex2(uv: vec2<f32>) -> vec4<f32> { return rune_tex_sample(t_tex2, u_rune.tex[2], uv); }
fn rune_tex3(uv: vec2<f32>) -> vec4<f32> { return rune_tex_sample(t_tex3, u_rune.tex[3], uv); }

fn rune_tex0_srgb(uv: vec2<f32>) -> vec4<f32> { return rune_to_srgb(rune_tex0(uv)); }
fn rune_tex1_srgb(uv: vec2<f32>) -> vec4<f32> { return rune_to_srgb(rune_tex1(uv)); }
fn rune_tex2_srgb(uv: vec2<f32>) -> vec4<f32> { return rune_to_srgb(rune_tex2(uv)); }
fn rune_tex3_srgb(uv: vec2<f32>) -> vec4<f32> { return rune_to_srgb(rune_tex3(uv)); }

fn rune_tex0_size() -> vec2<f32> { return u_rune.tex[0].size; }
fn rune_tex1_size() -> vec2<f32> { return u_rune.tex[1].size; }
fn rune_tex2_size() -> vec2<f32> { return u_rune.tex[2].size; }
fn rune_tex3_size() -> vec2<f32> { return u_rune.tex[3].size; }

fn rune_tex_size(index: u32) -> vec2<f32> {
    return u_rune.tex[min(index, 3u)].size;
}

fn rune_param(index: u32) -> f32 {
    let clamped = min(index, 63u);
    let v = u_rune.params[clamped >> 2u];
    let lane = clamped & 3u;
    if (lane == 0u) { return v.x; }
    if (lane == 1u) { return v.y; }
    if (lane == 2u) { return v.z; }
    return v.w;
}
"#;
// Keep below the verbatim `r#"` arm so `split_once` extractors read the raw prelude.
/// WGSL prelude prepended before every caller-supplied element fragment shader on `wasm32`
/// (minified via `rune_render_core::wgsl_minify::minify` to preserve the exact WGSL token stream).
#[cfg(target_arch = "wasm32")]
pub const ELEMENT_SHADER_PRELUDE_WGSL: &str = "struct RuneShaderTex{atlas_uv:vec4<f32>,place_rect:vec4<f32>,size:vec2<f32>,flags:u32,_pad:u32,};struct RuneShaderUniforms{size:vec2<f32>,pixel_size:vec2<f32>,layer_offset:vec2<f32>,layer_size:vec2<f32>,scale:f32,time:f32,param_count:u32,srgb_blend:u32,params:array<vec4<f32>,16>,tex:array<RuneShaderTex,4>,};struct RuneShaderIn{@builtin(position)pos:vec4<f32>,@location(0)uv:vec2<f32>,};@group(0)@binding(0)var t_src:texture_2d<f32>;@group(0)@binding(1)var s_src:sampler;@group(0)@binding(2)var<uniform>u_rune:RuneShaderUniforms;@group(0)@binding(3)var t_tex0:texture_2d<f32>;@group(0)@binding(4)var t_tex1:texture_2d<f32>;@group(0)@binding(5)var t_tex2:texture_2d<f32>;@group(0)@binding(6)var t_tex3:texture_2d<f32>;@vertex fn rune_vs_main(@builtin(vertex_index)vi:u32)->RuneShaderIn{let x=f32((vi<<1u)&2u);let y=f32(vi&2u);let layer_uv=vec2<f32>(x,1.0-y);let el_px=layer_uv*u_rune.layer_size+u_rune.layer_offset;let safe_size=max(u_rune.pixel_size,vec2<f32>(1.0));var out:RuneShaderIn;out.pos=vec4<f32>(x*2.0-1.0,y*2.0-1.0,0.0,1.0);out.uv=el_px/safe_size;return out;}fn rune_src_uv(uv:vec2<f32>)->vec2<f32>{let tex_px=uv*u_rune.pixel_size-u_rune.layer_offset;let max_px=max(u_rune.layer_size-vec2<f32>(0.5),vec2<f32>(0.5));let clamped=clamp(tex_px,vec2<f32>(0.5),max_px);return clamped/vec2<f32>(textureDimensions(t_src));}fn rune_sample(uv:vec2<f32>)->vec4<f32>{let tex_px=uv*u_rune.pixel_size-u_rune.layer_offset;if(tex_px.x<0.0||tex_px.y<0.0||tex_px.x>u_rune.layer_size.x||tex_px.y>u_rune.layer_size.y){return vec4<f32>(0.0);}return textureSampleLevel(t_src,s_src,rune_src_uv(uv),0.0);}fn rune_linear_to_srgb(x:vec3<f32>)->vec3<f32>{let v=clamp(x,vec3<f32>(0.0),vec3<f32>(1.0));var res=1.055*pow(v,vec3<f32>(1.0/2.4))-0.055;if(v.x<=0.0031308){res.x=v.x*12.92;}if(v.y<=0.0031308){res.y=v.y*12.92;}if(v.z<=0.0031308){res.z=v.z*12.92;}return res;}fn rune_srgb_to_linear(x:vec3<f32>)->vec3<f32>{let v=clamp(x,vec3<f32>(0.0),vec3<f32>(1.0));var res=pow((v+0.055)/1.055,vec3<f32>(2.4));if(v.x<=0.04045){res.x=v.x/12.92;}if(v.y<=0.04045){res.y=v.y/12.92;}if(v.z<=0.04045){res.z=v.z/12.92;}return res;}fn rune_to_srgb(c:vec4<f32>)->vec4<f32>{if(c.a<=0.0){return vec4<f32>(0.0);}let straight=c.rgb/c.a;if(u_rune.srgb_blend!=0u){return vec4<f32>(straight,c.a);}return vec4<f32>(rune_linear_to_srgb(straight),c.a);}fn rune_from_srgb(c:vec4<f32>)->vec4<f32>{let a=clamp(c.a,0.0,1.0);if(u_rune.srgb_blend!=0u){return vec4<f32>(clamp(c.rgb,vec3<f32>(0.0),vec3<f32>(1.0))*a,a);}return vec4<f32>(rune_srgb_to_linear(c.rgb)*a,a);}fn rune_sample_srgb(uv:vec2<f32>)->vec4<f32>{return rune_to_srgb(rune_sample(uv));}fn rune_p3_to_srgb_linear(c:vec3<f32>)->vec3<f32>{return vec3<f32>(1.2249402*c.r-0.22494018*c.g,-0.042056955*c.r+1.042057*c.g,-0.019637555*c.r-0.07863605*c.g+1.0982736*c.b,);}fn rune_tex_convert(c:vec4<f32>,premultiplied:bool,display_p3:bool)->vec4<f32>{if(u_rune.srgb_blend!=0u){if(c.a<=0.0){return vec4<f32>(0.0);}let lin=select(c.rgb,c.rgb/c.a,premultiplied&&c.a<1.0);let srgb_lin=select(lin,rune_p3_to_srgb_linear(lin),display_p3);return vec4<f32>(rune_linear_to_srgb(srgb_lin)*c.a,c.a);}if(premultiplied){return c;}return vec4<f32>(c.rgb*c.a,c.a);}fn rune_tex_sample(tex:texture_2d<f32>,slot:RuneShaderTex,uv:vec2<f32>)->vec4<f32>{if(slot.atlas_uv.z<=0.0||slot.atlas_uv.w<=0.0||slot.place_rect.z<=0.0||slot.place_rect.w<=0.0){return vec4<f32>(0.0);}let local_px=uv*u_rune.pixel_size-slot.place_rect.xy;if(local_px.x<0.0||local_px.y<0.0||local_px.x>slot.place_rect.z||local_px.y>slot.place_rect.w){return vec4<f32>(0.0);}let premultiplied=(slot.flags&1u)!=0u;let nearest=(slot.flags&4u)!=0u;let display_p3=(slot.flags&8u)!=0u;let srgb_blend=u_rune.srgb_blend!=0u;let lo=vec2<i32>(slot.atlas_uv.xy);let hi=max(lo+vec2<i32>(slot.atlas_uv.zw)-vec2<i32>(1),lo);let uv_pos=local_px*slot.atlas_uv.zw/slot.place_rect.zw;var c:vec4<f32>;if(nearest){let t=clamp(lo+vec2<i32>(floor(uv_pos)),lo,hi);c=rune_tex_convert(textureLoad(tex,t,0),premultiplied,display_p3);}else if(premultiplied&&!srgb_blend){let tex_dim=vec2<f32>(textureDimensions(tex,0));let lo_f=vec2<f32>(lo);let hi_f=vec2<f32>(hi);let sample_uv=clamp(lo_f+uv_pos,lo_f+vec2<f32>(0.5),hi_f+vec2<f32>(0.5))/tex_dim;c=textureSampleLevel(tex,s_src,sample_uv,0.0);}else{let local=uv_pos-vec2<f32>(0.5);let base=floor(local);let f=local-base;let t0=clamp(lo+vec2<i32>(base),lo,hi);let t1=clamp(lo+vec2<i32>(base)+vec2<i32>(1,1),lo,hi);let c00=rune_tex_convert(textureLoad(tex,t0,0),premultiplied,display_p3);let c10=rune_tex_convert(textureLoad(tex,vec2<i32>(t1.x,t0.y),0),premultiplied,display_p3);let c01=rune_tex_convert(textureLoad(tex,vec2<i32>(t0.x,t1.y),0),premultiplied,display_p3);let c11=rune_tex_convert(textureLoad(tex,t1,0),premultiplied,display_p3);c=mix(mix(c00,c10,f.x),mix(c01,c11,f.x),f.y);}if(display_p3&&!srgb_blend){c=vec4<f32>(rune_p3_to_srgb_linear(c.rgb),c.a);}return c;}fn rune_tex0(uv:vec2<f32>)->vec4<f32>{return rune_tex_sample(t_tex0,u_rune.tex[0],uv);}fn rune_tex1(uv:vec2<f32>)->vec4<f32>{return rune_tex_sample(t_tex1,u_rune.tex[1],uv);}fn rune_tex2(uv:vec2<f32>)->vec4<f32>{return rune_tex_sample(t_tex2,u_rune.tex[2],uv);}fn rune_tex3(uv:vec2<f32>)->vec4<f32>{return rune_tex_sample(t_tex3,u_rune.tex[3],uv);}fn rune_tex0_srgb(uv:vec2<f32>)->vec4<f32>{return rune_to_srgb(rune_tex0(uv));}fn rune_tex1_srgb(uv:vec2<f32>)->vec4<f32>{return rune_to_srgb(rune_tex1(uv));}fn rune_tex2_srgb(uv:vec2<f32>)->vec4<f32>{return rune_to_srgb(rune_tex2(uv));}fn rune_tex3_srgb(uv:vec2<f32>)->vec4<f32>{return rune_to_srgb(rune_tex3(uv));}fn rune_tex0_size()->vec2<f32>{return u_rune.tex[0].size;}fn rune_tex1_size()->vec2<f32>{return u_rune.tex[1].size;}fn rune_tex2_size()->vec2<f32>{return u_rune.tex[2].size;}fn rune_tex3_size()->vec2<f32>{return u_rune.tex[3].size;}fn rune_tex_size(index:u32)->vec2<f32>{return u_rune.tex[min(index,3u)].size;}fn rune_param(index:u32)->f32{let clamped=min(index,63u);let v=u_rune.params[clamped>>2u];let lane=clamped&3u;if(lane==0u){return v.x;}if(lane==1u){return v.y;}if(lane==2u){return v.z;}return v.w;}";

/// What Rune draws for an `El::shader` layer while its GPU pipeline is compiling
/// asynchronously (on a native background worker thread or a WebGPU async error scope).
///
/// Defaults to [`Self::Unshaded`], which draws the element and its subtree without the shader
/// until compilation settles. Reveal-style shaders that mount the element masked or cut away can
/// opt into [`Self::Hidden`] so the unmasked element never flashes on screen during first compile.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ShaderPending {
    /// Draw the element and its subtree unshaded while its shader pipeline compiles (default).
    #[default]
    Unshaded = 0,
    /// Skip drawing the layer and its subtree while its shader pipeline compiles. Once
    /// compilation settles, the worker wakes the window so the shaded element renders on the next
    /// frame. If compilation fails, the layer still falls back to drawing unshaded.
    Hidden = 1,
}

/// Compilation readiness status of a custom element [`ShaderSpec`] on a window's or overlay's GPU
/// renderer.
///
/// Unseen specs, specs queued for prewarming, and specs currently compiling asynchronously all
/// report [`Self::Pending`]. Once compilation settles, the status transitions to [`Self::Ready`]
/// or [`Self::Failed`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ShaderStatus {
    /// Pipeline is not yet compiled (unseen, queued, or compiling asynchronously).
    #[default]
    Pending = 0,
    /// Pipeline compiled and validated; drawing with this spec shades on the next frame.
    Ready = 1,
    /// Compilation or validation failed; drawing with this spec falls back unshaded.
    Failed = 2,
}

impl ShaderStatus {
    /// Whether this shader has not finished compiling yet.
    #[inline]
    pub const fn is_pending(self) -> bool {
        matches!(self, Self::Pending)
    }

    /// Whether this shader's pipeline is compiled and ready to shade without fallback.
    #[inline]
    pub const fn is_ready(self) -> bool {
        matches!(self, Self::Ready)
    }

    /// Whether compiling or validating this shader failed.
    #[inline]
    pub const fn is_failed(self) -> bool {
        matches!(self, Self::Failed)
    }
}

const _: () = {
    assert!(size_of::<ShaderStatus>() == 1);
};

#[cfg(test)]
#[path = "shader_spec_fast_tests.rs"]
mod shader_spec_fast_tests;
