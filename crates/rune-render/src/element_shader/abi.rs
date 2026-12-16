//! WGSL prelude, uniform ABI, draw descriptor, and low-level pipeline construction for per-element
//! custom fragment shaders (`El::shader`).
use std::mem::{offset_of, size_of};
use std::num::NonZeroU64;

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
        Self { source, entry_point, hash }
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
            && (std::sync::Arc::ptr_eq(&self.entry_point, &other.entry_point) || self.entry_point == other.entry_point)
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

/// Sentinel placed in `Instance::params[3]` on a `Kind::Layer` marker that carries a custom
/// element shader (distinct from `0.0` plain layers and `1.0` `El::cache` layers).
pub const LAYER_SHADER_PARAM: f32 = 2.0;

/// Maximum number of compiled element-shader pipelines retained in the per-device and
/// per-renderer LRU caches.
pub const MAX_SHADER_PIPELINES: usize = 64;

/// WGSL prelude prepended before every caller-supplied element fragment shader.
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
    return select(1.055 * pow(v, vec3<f32>(1.0 / 2.4)) - 0.055, v * 12.92, v <= vec3<f32>(0.0031308));
}

fn rune_srgb_to_linear(x: vec3<f32>) -> vec3<f32> {
    let v = clamp(x, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(pow((v + 0.055) / 1.055, vec3<f32>(2.4)), v / 12.92, v <= vec3<f32>(0.04045));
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

/// Uniform buffer ABI for one auxiliary texture slot, matching `RuneShaderTex` in
/// [`ELEMENT_SHADER_PRELUDE_WGSL`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ShaderTexUniform {
    pub atlas_uv: [f32; 4],
    pub place_rect: [f32; 4],
    pub size: [f32; 2],
    pub flags: u32,
    pub _pad: u32,
}

/// Uniform buffer ABI matching `RuneShaderUniforms` in [`ELEMENT_SHADER_PRELUDE_WGSL`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct UniformBlock {
    pub size: [f32; 2],
    pub pixel_size: [f32; 2],
    pub layer_offset: [f32; 2],
    pub layer_size: [f32; 2],
    pub scale: f32,
    pub time: f32,
    pub param_count: u32,
    pub srgb_blend: u32,
    pub params: [[f32; 4]; 16],
    pub tex: [ShaderTexUniform; MAX_SHADER_TEXTURES],
}

const _: () = {
    assert!(size_of::<ShaderTexUniform>() == 48);
    assert!(offset_of!(ShaderTexUniform, atlas_uv) == 0);
    assert!(offset_of!(ShaderTexUniform, place_rect) == 16);
    assert!(offset_of!(ShaderTexUniform, size) == 32);
    assert!(offset_of!(ShaderTexUniform, flags) == 40);
    assert!(size_of::<UniformBlock>() == 496);
    assert!(offset_of!(UniformBlock, size) == 0);
    assert!(offset_of!(UniformBlock, pixel_size) == 8);
    assert!(offset_of!(UniformBlock, layer_offset) == 16);
    assert!(offset_of!(UniformBlock, layer_size) == 24);
    assert!(offset_of!(UniformBlock, scale) == 32);
    assert!(offset_of!(UniformBlock, time) == 36);
    assert!(offset_of!(UniformBlock, param_count) == 40);
    assert!(offset_of!(UniformBlock, srgb_blend) == 44);
    assert!(offset_of!(UniformBlock, params) == 48);
    assert!(offset_of!(UniformBlock, tex) == 304);
};
crate::pod::impl_pod_zeroable!(ShaderTexUniform {
    atlas_uv: [f32; 4], place_rect: [f32; 4], size: [f32; 2], flags: u32, _pad: u32,
});
crate::pod::impl_pod_zeroable!(UniformBlock {
    size: [f32; 2], pixel_size: [f32; 2], layer_offset: [f32; 2], layer_size: [f32; 2],
    scale: f32, time: f32, param_count: u32, srgb_blend: u32,
    params: [[f32; 4]; 16], tex: [ShaderTexUniform; MAX_SHADER_TEXTURES],
});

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

/// Resolved per-frame auxiliary `Pixels` texture slot on [`ElementShaderDraw`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ElementShaderTexture {
    /// Image atlas page index in `Renderer::images` (`None` when unbound or empty).
    pub page: Option<u32>,
    /// Atlas sub-rect in texels `[origin_x, origin_y, width, height]`.
    pub atlas_uv: [f32; 4],
    /// Placed rect in element-local device pixels `[offset_x, offset_y, width, height]`.
    pub place_rect: [f32; 4],
    /// Source image pixel dimensions `[width, height]`.
    pub size: [f32; 2],
    /// Sampling and color-space bitmask matching `KIND_IMAGE`.
    pub flags: u32,
    /// Content revision tag (`(pixels_id, generation_and_frame)`) hashed into `state_hash`.
    pub content_tag: (u64, u64),
}

/// Resolved per-frame draw descriptor emitted by `RuntimeCore` for one `El::shader` layer.
#[derive(Clone, Debug)]
pub struct ElementShaderDraw {
    /// Index of the owning `Kind::Layer` instance in `RuntimeCore::instances`.
    pub layer_instance: u32,
    /// Content-addressed WGSL fragment shader specification.
    pub spec: ShaderSpec,
    /// Logical element size in points `[width, height]`.
    pub logical_size: [f32; 2],
    /// Element's own rect in window device pixels `[x, y, width, height]`.
    pub element_rect: [f32; 4],
    /// Effective device scale factor (device pixels per logical point).
    pub scale: f32,
    /// Elapsed runtime seconds when opt-in clock is enabled; `0.0` otherwise.
    pub time: f32,
    /// Resolved caller uniform scalars packed into 16 x `vec4<f32>`.
    pub params: [[f32; 4]; 16],
    /// Active `f32` scalar count (`0..=64`).
    pub param_count: u32,
    /// Pending-compile behavior while the pipeline compiles asynchronously.
    pub pending: ShaderPending,
    /// Resolved auxiliary `Pixels` texture slots (`t_tex0`..`t_tex3`).
    pub textures: [ElementShaderTexture; MAX_SHADER_TEXTURES],
    /// Bitwise hash of shader identity and all resolved uniform/texture inputs, packed into the
    /// `Kind::Layer` marker's `uv` field so `Damage::plan` detects uniform/time/texture updates.
    pub state_hash: u64,
}

impl ElementShaderDraw {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        layer_instance: u32,
        spec: ShaderSpec,
        logical_size: [f32; 2],
        element_rect: [f32; 4],
        scale: f32,
        time: f32,
        params: [[f32; 4]; 16],
        param_count: u32,
    ) -> Self {
        let pending = ShaderPending::Unshaded;
        let textures = [ElementShaderTexture::default(); MAX_SHADER_TEXTURES];
        let state_hash = hash_draw_state(
            spec.content_hash(),
            logical_size,
            element_rect,
            scale,
            time,
            &params,
            param_count,
            pending,
            &textures,
        );
        Self {
            layer_instance,
            spec,
            logical_size,
            element_rect,
            scale,
            time,
            params,
            param_count,
            pending,
            textures,
            state_hash,
        }
    }

    /// Sets how this layer behaves while its shader pipeline is compiling asynchronously,
    /// updating `state_hash` so damage and frame-equality checks observe changes.
    pub fn with_pending(mut self, pending: ShaderPending) -> Self {
        self.pending = pending;
        self.state_hash = hash_draw_state(
            self.spec.content_hash(),
            self.logical_size,
            self.element_rect,
            self.scale,
            self.time,
            &self.params,
            self.param_count,
            self.pending,
            &self.textures,
        );
        self
    }

    /// Attaches resolved auxiliary `Pixels` texture slots and refreshes `state_hash`.
    pub fn with_textures(mut self, textures: [ElementShaderTexture; MAX_SHADER_TEXTURES]) -> Self {
        self.textures = textures;
        self.state_hash = hash_draw_state(
            self.spec.content_hash(),
            self.logical_size,
            self.element_rect,
            self.scale,
            self.time,
            &self.params,
            self.param_count,
            self.pending,
            &self.textures,
        );
        self
    }

    /// Translates the element rect in device pixels (used by isolated subtree captures and
    /// origin-translated scaled paints) so `layer_offset` and `state_hash` stay aligned with
    /// translated layer instances.
    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.element_rect[0] += dx;
        self.element_rect[1] += dy;
        self.state_hash = hash_draw_state(
            self.spec.content_hash(),
            self.logical_size,
            self.element_rect,
            self.scale,
            self.time,
            &self.params,
            self.param_count,
            self.pending,
            &self.textures,
        );
    }

    pub fn uniform_block(&self, layer_rect: [f32; 4], srgb_blend: bool) -> UniformBlock {
        self.uniform_block_with_bound(layer_rect, srgb_blend, (1u8 << MAX_SHADER_TEXTURES) - 1)
    }

    pub fn uniform_block_with_bound(&self, layer_rect: [f32; 4], srgb_blend: bool, bound_mask: u8) -> UniformBlock {
        let tex = std::array::from_fn(|i| {
            let slot = self.textures[i];
            if slot.page.is_some() && (bound_mask & (1u8 << i)) != 0 {
                ShaderTexUniform {
                    atlas_uv: slot.atlas_uv,
                    place_rect: slot.place_rect,
                    size: slot.size,
                    flags: slot.flags,
                    _pad: 0,
                }
            } else {
                ShaderTexUniform::default()
            }
        });
        UniformBlock {
            size: self.logical_size,
            pixel_size: [self.element_rect[2].max(1.0), self.element_rect[3].max(1.0)],
            layer_offset: [layer_rect[0] - self.element_rect[0], layer_rect[1] - self.element_rect[1]],
            layer_size: [layer_rect[2].max(1.0), layer_rect[3].max(1.0)],
            scale: self.scale,
            time: self.time,
            param_count: self.param_count,
            srgb_blend: u32::from(srgb_blend),
            params: self.params,
            tex,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn hash_draw_state(
    spec_hash: u64,
    logical_size: [f32; 2],
    element_rect: [f32; 4],
    scale: f32,
    time: f32,
    params: &[[f32; 4]; 16],
    param_count: u32,
    pending: ShaderPending,
    textures: &[ElementShaderTexture; MAX_SHADER_TEXTURES],
) -> u64 {
    use std::hash::Hasher;
    let mut h = rune_motion::Fx::default();
    h.write_u64(spec_hash);
    for v in logical_size {
        h.write_u32(v.to_bits());
    }
    for v in element_rect {
        h.write_u32(v.to_bits());
    }
    h.write_u32(scale.to_bits());
    h.write_u32(time.to_bits());
    h.write_u32(param_count);
    h.write_u8(pending as u8);
    let active_vecs = (param_count as usize).div_ceil(4).min(16);
    for v in &params[..active_vecs] {
        for lane in v {
            h.write_u32(lane.to_bits());
        }
    }
    for t in textures {
        h.write_u32(t.page.unwrap_or(u32::MAX));
        if t.page.is_some() {
            for v in t.atlas_uv {
                h.write_u32(v.to_bits());
            }
            for v in t.place_rect {
                h.write_u32(v.to_bits());
            }
            for v in t.size {
                h.write_u32(v.to_bits());
            }
            h.write_u32(t.flags);
            h.write_u64(t.content_tag.0);
            h.write_u64(t.content_tag.1);
        }
    }
    h.finish()
}

pub fn build_base(device: &rune_gpu::Device) -> super::super::pipelines::cache::ElementShaderBase {
    let tex_entry = |binding: u32| rune_gpu::BindGroupLayoutEntry {
        binding,
        visibility: rune_gpu::ShaderStages::FRAGMENT,
        ty: rune_gpu::BindingType::Texture {
            sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
            view_dimension: rune_gpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    };
    let bind_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: Some("element shader inputs"),
        entries: &[
            tex_entry(0),
            rune_gpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: rune_gpu::ShaderStages::FRAGMENT,
                ty: rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering),
                count: None,
            },
            rune_gpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: rune_gpu::ShaderStages::VERTEX_FRAGMENT,
                ty: rune_gpu::BindingType::Buffer {
                    ty: rune_gpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(size_of::<UniformBlock>() as u64),
                },
                count: None,
            },
            tex_entry(3),
            tex_entry(4),
            tex_entry(5),
            tex_entry(6),
        ],
    });
    let pipeline_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("element shader"),
        bind_group_layouts: &[Some(&bind_layout)],
        immediate_size: 0,
    });
    let sampler = device.create_sampler(&rune_gpu::SamplerDescriptor {
        label: Some("element shader sampler"),
        mag_filter: rune_gpu::FilterMode::Linear,
        min_filter: rune_gpu::FilterMode::Linear,
        address_mode_u: rune_gpu::AddressMode::ClampToEdge,
        address_mode_v: rune_gpu::AddressMode::ClampToEdge,
        address_mode_w: rune_gpu::AddressMode::ClampToEdge,
        ..Default::default()
    });
    let empty_texture = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("element shader empty texture"),
        size: rune_gpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Rgba8UnormSrgb,
        usage: rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let empty_view = empty_texture.create_view(&Default::default());
    let _empty_texture = std::sync::Arc::new(rune_staging::OwnedTexture::from(empty_texture));
    super::super::pipelines::cache::ElementShaderBase { bind_layout, pipeline_layout, sampler, _empty_texture, empty_view }
}

pub fn build_pipeline(
    device: &rune_gpu::Device,
    pipeline_layout: &rune_gpu::PipelineLayout,
    format: rune_gpu::TextureFormat,
    spec: &ShaderSpec,
) -> rune_gpu::RenderPipeline {
    let mut full = String::with_capacity(ELEMENT_SHADER_PRELUDE_WGSL.len() + spec.source().len() + 2);
    full.push_str(ELEMENT_SHADER_PRELUDE_WGSL);
    full.push('\n');
    full.push_str(spec.source());
    let pipeline = {
        rune_gpu::register_wgsl_compiler();
        let module = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
            label: Some("element shader"),
            source: rune_gpu::ShaderSource::Wgsl(full.into()),
        });
        let pipeline_cache = super::super::pipelines::cache::borrow_pipeline_cache(device);
        crate::pipelines::cache::create_render_pipeline(
            device,
            &rune_gpu::RenderPipelineDescriptor {
                label: Some("element shader"),
                layout: Some(pipeline_layout),
                vertex: rune_gpu::VertexState {
                    module: &module,
                    entry_point: Some("rune_vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(rune_gpu::FragmentState {
                    module: &module,
                    entry_point: Some(spec.entry_point()),
                    compilation_options: Default::default(),
                    targets: &[Some(rune_gpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: rune_gpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: pipeline_cache.as_deref(),
            },
        )
    };
    super::super::pipelines::cache::note_pipeline_compiled(device);
    pipeline
}
