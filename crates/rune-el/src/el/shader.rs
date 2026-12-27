//! Per-element custom WGSL fragment shaders (`El::shader`), content-keyed shader specifications
//! (`ShaderSpec`) and static or `Live`-backed uniform blocks (`ShaderUniforms`).
use std::rc::Rc;
use std::sync::Arc;

use crate::color::Color;
use crate::el::El;
use rune_motion::Anim;

use crate::live::{Binding, Bound, Live, Property, Source};
use crate::pixels::Pixels;
use crate::SurfaceFit;

pub use rune_paint::{
    MAX_SHADER_TEXTURES, MAX_SHADER_UNIFORM_BYTES, MAX_SHADER_UNIFORM_FLOATS, ShaderPending,
    ShaderSpec, ShaderStatus,
};

#[derive(Clone)]
enum LiveUniformSource {
    F32(Live<f32>),
    Vec2(Live<[f32; 2]>),
    Vec4(Live<[f32; 4]>),
    Color(Live<Color>),
}

impl LiveUniformSource {
    #[inline]
    fn source(&self) -> &Arc<Source> {
        match self {
            Self::F32(v) => &v.source,
            Self::Vec2(v) => &v.source,
            Self::Vec4(v) => &v.source,
            Self::Color(v) => &v.source,
        }
    }

    #[inline]
    fn read_into(&self, dst: &mut [f32]) {
        match self {
            Self::F32(v) => {
                if let Some(slot) = dst.first_mut() {
                    *slot = v.get();
                }
            }
            Self::Vec2(v) => {
                let vals = v.get();
                for (d, s) in dst.iter_mut().zip(vals) {
                    *d = s;
                }
            }
            Self::Vec4(v) => {
                let vals = v.get();
                for (d, s) in dst.iter_mut().zip(vals) {
                    *d = s;
                }
            }
            Self::Color(v) => {
                let c = v.get();
                for (d, s) in dst.iter_mut().zip([c.r, c.g, c.b, c.a]) {
                    *d = s;
                }
            }
        }
    }
}

impl std::fmt::Debug for LiveUniformSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::F32(_) => f.write_str("Live<f32>"),
            Self::Vec2(_) => f.write_str("Live<[f32; 2]>"),
            Self::Vec4(_) => f.write_str("Live<[f32; 4]>"),
            Self::Color(_) => f.write_str("Live<Color>"),
        }
    }
}

impl PartialEq for LiveUniformSource {
    fn eq(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
            && Arc::ptr_eq(self.source(), other.source())
    }
}

#[derive(Clone, Debug, PartialEq)]
struct LiveUniformBinding {
    offset: u8,
    lanes: u8,
    value: LiveUniformSource,
    enter: Option<Anim>,
    leave: Option<Anim>,
}

impl LiveUniformBinding {
    #[inline]
    fn is_smoothed(&self) -> bool {
        self.enter.is_some() || self.leave.is_some()
    }

    #[inline]
    fn property(&self) -> Property {
        match self.value {
            LiveUniformSource::F32(_) => Property::ShaderF32(self.offset),
            LiveUniformSource::Vec2(_) => Property::ShaderVec2(self.offset),
            LiveUniformSource::Vec4(_) => Property::ShaderVec4(self.offset),
            LiveUniformSource::Color(_) => Property::ShaderColor(self.offset),
        }
    }
}

/// Caller uniform parameters for an [`ElementShader`], packing up to
/// [`MAX_SHADER_UNIFORM_FLOATS`] `f32` scalars (16 `vec4<f32>` slots = 256 bytes) with optional
/// [`Live`] bindings that update at display rate without view rebuilds.
///
/// Scalars are packed sequentially in float order into `u_rune.params: array<vec4<f32>, 16>`:
/// float index `k` lives at `u_rune.params[k / 4][k % 4]` (or read directly with the WGSL helper
/// `rune_param(k)`). Values pushed past the 64-float capacity are ignored.
#[derive(Clone, Debug)]
pub struct ShaderUniforms {
    values: [f32; MAX_SHADER_UNIFORM_FLOATS],
    len: u8,
    live: Vec<LiveUniformBinding>,
}

impl Default for ShaderUniforms {
    fn default() -> Self {
        Self::new()
    }
}

impl PartialEq for ShaderUniforms {
    fn eq(&self, other: &Self) -> bool {
        if self.len != other.len || self.live != other.live {
            return false;
        }
        let n = usize::from(self.len);
        self.values[..n]
            .iter()
            .zip(&other.values[..n])
            .all(|(a, b)| a.to_bits() == b.to_bits())
    }
}

impl ShaderUniforms {
    /// Creates an empty uniform block.
    pub const fn new() -> Self {
        Self {
            values: [0.0; MAX_SHADER_UNIFORM_FLOATS],
            len: 0,
            live: Vec::new(),
        }
    }

    /// Number of `f32` scalars currently packed into this block (`0..=64`).
    #[inline]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    /// Whether no uniform values have been added.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Whether any slot is driven by a [`Live`] value.
    #[inline]
    pub fn has_live(&self) -> bool {
        !self.live.is_empty()
    }

    /// Appends one `f32` scalar.
    pub fn f32(mut self, value: f32) -> Self {
        self.push_slice(&[value]);
        self
    }

    /// Appends a `[f32; 2]` pair.
    pub fn vec2(mut self, value: [f32; 2]) -> Self {
        self.push_slice(&value);
        self
    }

    /// Appends a `[f32; 4]` vector.
    pub fn vec4(mut self, value: [f32; 4]) -> Self {
        self.push_slice(&value);
        self
    }

    /// Appends a linear RGBA [`Color`] as four floats `[r, g, b, a]`.
    pub fn color(mut self, color: Color) -> Self {
        self.push_slice(&[color.r, color.g, color.b, color.a]);
        self
    }

    /// Appends raw little-endian uniform bytes, zero-padded to a 4-byte multiple and truncated to
    /// remaining capacity (up to [`MAX_SHADER_UNIFORM_BYTES`]).
    pub fn bytes(mut self, raw: &[u8]) -> Self {
        let (chunks, rem) = raw.as_chunks::<4>();
        for &chunk in chunks {
            if usize::from(self.len) >= MAX_SHADER_UNIFORM_FLOATS {
                return self;
            }
            let bits = u32::from_le_bytes(chunk);
            self.values[usize::from(self.len)] = f32::from_bits(bits);
            self.len += 1;
        }
        if !rem.is_empty() && usize::from(self.len) < MAX_SHADER_UNIFORM_FLOATS {
            let mut tail = [0u8; 4];
            tail[..rem.len()].copy_from_slice(rem);
            self.values[usize::from(self.len)] = f32::from_bits(u32::from_le_bytes(tail));
            self.len += 1;
        }
        self
    }

    /// Appends a [`Live<f32>`] or smoothed [`Binding<f32>`] (e.g. `live.smooth(spring)` or
    /// `live.smooth_with(anim)`) slot sampled on each frame without rebuilding the view.
    pub fn live_f32(mut self, value: impl Into<Binding<f32>>) -> Self {
        let (live, enter, leave) = value.into().into_parts();
        self.push_live(1, LiveUniformSource::F32(live), enter, leave);
        self
    }

    /// Appends a [`Live<[f32; 2]>`] or smoothed [`Binding<[f32; 2]>`] slot sampled on each frame
    /// without rebuilding the view.
    pub fn live_vec2(mut self, value: impl Into<Binding<[f32; 2]>>) -> Self {
        let (live, enter, leave) = value.into().into_parts();
        self.push_live(2, LiveUniformSource::Vec2(live), enter, leave);
        self
    }

    /// Appends a [`Live<[f32; 4]>`] or smoothed [`Binding<[f32; 4]>`] slot sampled on each frame
    /// without rebuilding the view.
    pub fn live_vec4(mut self, value: impl Into<Binding<[f32; 4]>>) -> Self {
        let (live, enter, leave) = value.into().into_parts();
        self.push_live(4, LiveUniformSource::Vec4(live), enter, leave);
        self
    }

    /// Appends a [`Live<Color>`] or smoothed [`Binding<Color>`] slot (linear `[r, g, b, a]`)
    /// sampled on each frame without rebuilding the view.
    pub fn live_color(mut self, value: impl Into<Binding<Color>>) -> Self {
        let (live, enter, leave) = value.into().into_parts();
        self.push_live(4, LiveUniformSource::Color(live), enter, leave);
        self
    }

    fn push_slice(&mut self, values: &[f32]) {
        for &v in values {
            if usize::from(self.len) >= MAX_SHADER_UNIFORM_FLOATS {
                break;
            }
            self.values[usize::from(self.len)] = v;
            self.len += 1;
        }
    }

    fn push_live(
        &mut self,
        lanes: u8,
        source: LiveUniformSource,
        enter: Option<Anim>,
        leave: Option<Anim>,
    ) {
        let start = usize::from(self.len);
        if start + usize::from(lanes) > MAX_SHADER_UNIFORM_FLOATS {
            return;
        }
        source.read_into(&mut self.values[start..start + usize::from(lanes)]);
        self.live.push(LiveUniformBinding {
            offset: self.len,
            lanes,
            value: source,
            enter,
            leave,
        });
        self.len += lanes;
    }

    /// Resolves static uniform floats overlaid with the latest atomic values of all [`Live`]
    /// bindings into the 16 x `vec4<f32>` layout uploaded to `u_rune.params`.
    pub fn resolve(&self) -> ([[f32; 4]; 16], u32) {
        let mut flat = self.values;
        for binding in &self.live {
            let start = usize::from(binding.offset);
            let end = (start + usize::from(binding.lanes)).min(MAX_SHADER_UNIFORM_FLOATS);
            binding.value.read_into(&mut flat[start..end]);
        }
        let params = std::array::from_fn(|i| {
            let base = i * 4;
            [flat[base], flat[base + 1], flat[base + 2], flat[base + 3]]
        });
        (params, u32::from(self.len))
    }

    #[doc(hidden)] pub fn live_sources(&self) -> impl Iterator<Item = &Arc<Source>> {
        self.live.iter().map(|b| b.value.source())
    }

    #[inline]
    #[doc(hidden)] pub fn has_smoothed(&self) -> bool {
        self.live.iter().any(LiveUniformBinding::is_smoothed)
    }

    #[doc(hidden)] pub fn smoothed_bounds(&self) -> impl Iterator<Item = Bound> + '_ {
        self.live.iter().filter(|b| b.is_smoothed()).map(|b| Bound {
            source: Arc::clone(b.value.source()),
            property: b.property(),
            enter: b.enter,
            leave: b.leave,
            seen: None,
        })
    }

    #[doc(hidden)] pub fn smoothed_properties(&self) -> impl Iterator<Item = Property> + '_ {
        self.live.iter().filter(|b| b.is_smoothed()).map(LiveUniformBinding::property)
    }
}

#[derive(Clone, Debug)]
#[doc(hidden)] pub struct ShaderTexture {
    pixels: Pixels,
    fit: Option<SurfaceFit>,
}

impl ShaderTexture {
    #[inline]
    #[doc(hidden)] pub fn pixels(&self) -> &Pixels {
        &self.pixels
    }

    #[inline]
    #[doc(hidden)] pub const fn fit(&self) -> Option<SurfaceFit> {
        self.fit
    }
}

impl PartialEq for ShaderTexture {
    fn eq(&self, other: &Self) -> bool {
        self.fit == other.fit && Arc::ptr_eq(&self.pixels.source, &other.pixels.source)
    }
}

/// Custom WGSL fragment shader attachment for [`El::shader`].
///
/// Isolates the element and its subtree into an offscreen premultiplied texture
/// (`Renderer::layer_format`: `Bgra8Unorm` / `Rgba8Unorm` / `Bgra8UnormSrgb` / `Rgba8UnormSrgb` on SDR, `Rgba16Float` on HDR), passes it to the fragment shader, and composites the result back with the element's
/// opacity, clip, rounded corners, blur and transform.
///
/// Static shaders keep the runtime clock off by default so resting windows draw nothing. Call
/// [`Self::clock(true)`](Self::clock) or [`Self::with_clock`] to opt into `u_rune.time`.
#[derive(Clone, Debug, PartialEq)]
pub struct ElementShader {
    spec: ShaderSpec,
    uniforms: ShaderUniforms,
    textures: Vec<ShaderTexture>,
    clock: bool,
    pending: ShaderPending,
}

impl ElementShader {
    /// Creates an element shader from a [`ShaderSpec`] or WGSL fragment source string.
    pub fn new(spec: impl Into<ShaderSpec>) -> Self {
        crate::el::used::mark_shader(); rune_core::render_used::mark_element_shader(); rune_core::render_used::mark_layer_effects();
        Self {
            spec: spec.into(),
            uniforms: ShaderUniforms::new(),
            textures: Vec::new(),
            clock: false,
            pending: ShaderPending::Unshaded,
        }
    }

    /// Appends an auxiliary [`Pixels`] texture input bound to the next available shader slot
    /// (`t_tex0`..`t_tex3`, up to [`MAX_SHADER_TEXTURES`]), stretched across the element's `0..1`
    /// UV space like [`El::pixels`]. Slots pushed past capacity are ignored.
    pub fn texture(mut self, pixels: &Pixels) -> Self {
        rune_core::render_used::mark_block_image(); if self.textures.len() < MAX_SHADER_TEXTURES {
            self.textures.push(ShaderTexture { pixels: pixels.clone(), fit: None });
        }
        self
    }

    /// Appends an auxiliary [`Pixels`] texture input bound to the next available shader slot
    /// (`t_tex0`..`t_tex3`, up to [`MAX_SHADER_TEXTURES`]), placed inside the element's rectangle
    /// with `fit` matching [`El::pixels_fit`] (transparent outside the fitted box in
    /// [`SurfaceFit::Fit`], cropped in [`SurfaceFit::Fill`], stretched in [`SurfaceFit::Stretch`])
    /// and respecting the element's [`El::surface_anchor`], [`El::surface_unscaled`], and
    /// [`El::image_filter`]. Slots pushed past capacity are ignored.
    pub fn texture_fit(mut self, pixels: &Pixels, fit: SurfaceFit) -> Self {
        rune_core::render_used::mark_block_image(); if self.textures.len() < MAX_SHADER_TEXTURES {
            self.textures.push(ShaderTexture { pixels: pixels.clone(), fit: Some(fit) });
        }
        self
    }

    /// Replaces the caller uniform parameters for this shader.
    pub fn uniforms(mut self, uniforms: ShaderUniforms) -> Self {
        self.uniforms = uniforms;
        self
    }

    /// Opts into or out of the runtime animation clock (`u_rune.time`). Defaults to `false` so
    /// static shaders allow the window to go idle.
    pub fn clock(mut self, enabled: bool) -> Self {
        self.clock = enabled;
        self
    }

    /// Shorthand for [`Self::clock(true)`](Self::clock).
    pub fn with_clock(self) -> Self {
        self.clock(true)
    }

    /// Controls what Rune draws for this element while its GPU shader pipeline is still compiling
    /// asynchronously (defaults to [`ShaderPending::Unshaded`]).
    ///
    /// Pass [`ShaderPending::Hidden`] for reveal-style shaders that mount the element masked or
    /// cut away so the full unmasked element never flashes on screen before the first compile
    /// settles.
    pub fn pending(mut self, pending: ShaderPending) -> Self {
        self.pending = pending;
        self
    }

    /// Shorthand for [`Self::pending(ShaderPending::Hidden)`](Self::pending).
    pub fn hide_while_compiling(self) -> Self {
        self.pending(ShaderPending::Hidden)
    }

    /// Appends one static `f32` uniform parameter.
    pub fn uniform_f32(mut self, value: f32) -> Self {
        self.uniforms = self.uniforms.f32(value);
        self
    }

    /// Appends one static `[f32; 2]` uniform parameter.
    pub fn uniform_vec2(mut self, value: [f32; 2]) -> Self {
        self.uniforms = self.uniforms.vec2(value);
        self
    }

    /// Appends one static `[f32; 4]` uniform parameter.
    pub fn uniform_vec4(mut self, value: [f32; 4]) -> Self {
        self.uniforms = self.uniforms.vec4(value);
        self
    }

    /// Appends one static linear RGBA [`Color`] uniform parameter.
    pub fn uniform_color(mut self, color: Color) -> Self {
        self.uniforms = self.uniforms.color(color);
        self
    }

    /// Appends raw little-endian uniform bytes (padded to 4-byte float slots).
    pub fn uniform_bytes(mut self, raw: &[u8]) -> Self {
        self.uniforms = self.uniforms.bytes(raw);
        self
    }

    /// Appends a [`Live<f32>`] or smoothed [`Binding<f32>`] uniform parameter that animates
    /// without view rebuilds (for example `live.smooth(spring)` or `live.smooth_with(anim)`).
    pub fn live_f32(mut self, value: impl Into<Binding<f32>>) -> Self {
        self.uniforms = self.uniforms.live_f32(value);
        self
    }

    /// Appends a [`Live<[f32; 2]>`] or smoothed [`Binding<[f32; 2]>`] uniform parameter that
    /// animates without view rebuilds.
    pub fn live_vec2(mut self, value: impl Into<Binding<[f32; 2]>>) -> Self {
        self.uniforms = self.uniforms.live_vec2(value);
        self
    }

    /// Appends a [`Live<[f32; 4]>`] or smoothed [`Binding<[f32; 4]>`] uniform parameter that
    /// animates without view rebuilds.
    pub fn live_vec4(mut self, value: impl Into<Binding<[f32; 4]>>) -> Self {
        self.uniforms = self.uniforms.live_vec4(value);
        self
    }

    /// Appends a [`Live<Color>`] or smoothed [`Binding<Color>`] uniform parameter that animates
    /// without view rebuilds.
    pub fn live_color(mut self, value: impl Into<Binding<Color>>) -> Self {
        self.uniforms = self.uniforms.live_color(value);
        self
    }

    /// Shader source and content key.
    #[inline]
    pub fn spec(&self) -> &ShaderSpec {
        &self.spec
    }

    /// Caller uniform parameters.
    #[inline]
    pub fn uniform_data(&self) -> &ShaderUniforms {
        &self.uniforms
    }

    /// Whether this shader opted into the runtime clock (`u_rune.time`).
    #[inline]
    pub const fn uses_clock(&self) -> bool {
        self.clock
    }

    /// What Rune draws while this shader's GPU pipeline compiles asynchronously.
    #[inline]
    pub const fn pending_mode(&self) -> ShaderPending {
        self.pending
    }

    /// Number of auxiliary [`Pixels`] texture inputs bound to this shader (`0..=4`).
    #[inline]
    pub fn texture_count(&self) -> usize {
        self.textures.len()
    }

    /// Whether any uniform parameter is backed by a [`Live`] value.
    #[inline]
    pub fn has_live(&self) -> bool {
        self.uniforms.has_live()
    }

    #[inline]
    #[doc(hidden)] pub fn has_textures(&self) -> bool {
        !self.textures.is_empty()
    }

    #[inline]
    #[doc(hidden)] pub fn textures(&self) -> &[ShaderTexture] {
        &self.textures
    }

    #[doc(hidden)] pub fn live_sources(&self) -> impl Iterator<Item = &Arc<Source>> {
        self.uniforms.live_sources()
    }

    #[doc(hidden)] pub fn texture_sources(&self) -> impl Iterator<Item = &Arc<Source>> {
        self.textures.iter().map(|t| &t.pixels.source)
    }
}

impl El {
    /// Runs a custom WGSL fragment shader over this element and its rendered subtree.
    ///
    /// Rune isolates the element's subtree into an offscreen premultiplied texture
    /// (`Renderer::layer_format`: `Bgra8Unorm` / `Rgba8Unorm` / `Bgra8UnormSrgb` / `Rgba8UnormSrgb` on SDR, `Rgba16Float` on HDR),
    /// invokes the caller's fragment entry point (default `fs_main`), and composites the
    /// shaded output back with the element's clip, rounded corners, opacity, blur and transform.
    ///
    /// Rune prepends a prelude providing:
    /// - `@group(0) @binding(0) var t_src: texture_2d<f32>` (the element's isolated texture)
    /// - `@group(0) @binding(1) var s_src: sampler` (linear clamping sampler)
    /// - `@group(0) @binding(2) var<uniform> u_rune: RuneShaderUniforms` with `size`,
    ///   `pixel_size`, `layer_offset`, `layer_size`, `scale`, `time`, `param_count`,
    ///   `params: array<vec4<f32>, 16>`, and `tex: array<RuneShaderTex, 4>`
    /// - `@group(0) @binding(3..=6) var t_tex0..t_tex3: texture_2d<f32>` (auxiliary `Pixels` slots)
    /// - `RuneShaderIn { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> }`
    /// - Helpers: `rune_sample(uv)`, `rune_sample_srgb(uv)`, `rune_src_uv(uv)`,
    ///   `rune_tex0(uv)`..`rune_tex3(uv)`, `rune_tex0_srgb(uv)`..`rune_tex3_srgb(uv)`,
    ///   `rune_tex0_size()`..`rune_tex3_size()`, `rune_tex_size(index)`,
    ///   `rune_to_srgb(c)`, `rune_from_srgb(c)`, `rune_linear_to_srgb(rgb)`,
    ///   `rune_srgb_to_linear(rgb)`, and `rune_param(index)`.
    ///
    /// When shaders cannot run (on `CpuPainter`, when layer isolation is unavailable, or if WGSL
    /// compilation/validation fails), Rune draws the element unshaded without panicking.
    ///
    /// **Driver note (NVIDIA Tegra X1 Vulkan):** A vector `select` choosing between a constant
    /// `pow` and a constant division (such as a hand-written sRGB-to-linear helper called on a
    /// literal color) can evaluate the wrong branch on Tegra X1's shader compiler and render
    /// near-black. The prelude's `rune_srgb_to_linear`, `rune_linear_to_srgb`, and
    /// `rune_from_srgb` avoid this with per-component `if` branches; in custom WGSL, prefer those
    /// helpers, precompute constant linear colors, pass colors through uniforms, or branch per
    /// component.
    ///
    /// ```
    /// use rune::{Color, ElementShader, ShaderSpec, el};
    ///
    /// let invert = ShaderSpec::new(r#"
    ///     @fragment
    ///     fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    ///         let c = rune_sample_srgb(in.uv);
    ///         return rune_from_srgb(vec4<f32>(1.0 - c.rgb, c.a));
    ///     }
    /// "#);
    /// let card = el().size(64.0, 64.0).fill(Color::WHITE).shader(ElementShader::new(&invert));
    /// # let _ = card;
    /// ```
    pub fn shader(mut self, shader: ElementShader) -> Self {
        crate::el::used::mark_shader(); rune_core::render_used::mark_element_shader(); rune_core::render_used::mark_layer_effects();
        if let Some(cold) = self.cold.get_mut_if_some() {
            cold.live.retain(|b| !b.property.is_shader_uniform());
        }
        if shader.uniforms.has_smoothed() {
            for bound in shader.uniforms.smoothed_bounds() {
                self.bind_live(bound);
            }
        }
        self.vis.cold_mut().shader = Some(Rc::new(shader));
        self
    }
}
