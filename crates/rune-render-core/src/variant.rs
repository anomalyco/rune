//! Which uber shader a renderer draws with, as a state machine ([`Uber`]).
//!
//! `Classic` is shader.wgsl alone, the shader every renderer drew before glyphs could draw from
//! their outlines: its WGSL, layout and precompiled libraries are unchanged, so a Mac that keeps
//! the default text path draws exactly what it drew before. `Windfoil` is shader.wgsl with
//! outline.wgsl, whose glyphs can also draw from the outline store (binding 4). Renderers start
//! with Windfoil except on macOS; a Classic renderer
//! builds Windfoil the first time text asks for outlines. A Windfoil that can't be built leaves
//! the renderer Classic for good (`Unavailable`), and text falls back to its other rasterisers.

#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod coord;
pub(crate) mod demand;
#[doc(hidden)]
pub mod lcd;
pub mod pinned;
#[doc(hidden)]
pub mod windfoil_warm;

pub use lcd::Lcd;
pub use pinned::PinnedState;
pub use super::outlines::register_windfoil_render;
#[cfg(any(test, feature = "test-hooks"))]
pub use super::outlines::windfoil_render_registered;

use super::instance::shader_consts;
use super::*;
use rune_core::machine::Effects;

const _: () = {
    assert!(shader_consts::PINNED_KIND < 0.0);
    assert!(!shader_consts::OUTLINE_SUBPIXEL);
    // Keep `crates/rune-render/build.rs`'s `DXBC_PINNED_SPECS` table locked to `Kind` discriminants.
    assert!(
        Kind::Rect.as_u8() == 0 && Kind::Shadow.as_u8() == 1 && Kind::Glyph.as_u8() == 2
            && Kind::Triangle.as_u8() == 6 && Kind::Image.as_u8() == 7 && Kind::Layer.as_u8() == 8
    );
};

/// Windfoil's WGSL: shader.wgsl with outline.wgsl's glyph branch, joined when Rune builds
/// (`build.rs`, render/uber_wgsl.rs).
pub fn windfoil_wgsl() -> &'static str {
    super::uber_wgsl::windfoil()
}

/// Windfoil's fragment entry, which the subpixel variant renames for its own entry to call.
const FS_ENTRY: &str = super::uber_wgsl::FS_ENTRY;
/// Mean subpixel coverage floor below which dual-source text emits zero (`DUAL_ENTRY`).
pub use rune_paint::LCD_MEAN_EPSILON;
#[cfg(not(target_arch = "wasm32"))]
pub const DUAL_ENTRY: &str = r#"
struct DualOut {
    @location(0) @blend_src(0) color: vec4<f32>,
    @location(0) @blend_src(1) blend: vec4<f32>,
}

// Windfoil's fragment, with each colour channel blended by its own coverage where the glyph
// drawn set one (`lcd_cov`): subpixel text. Everything else blends as premultiplied alpha.
@fragment
fn fs(i: Out) -> DualOut {
    let c = fs_premul(i);
    if (lcd_cov.w == 0.0) {
        return DualOut(c, vec4<f32>(c.a));
    }
    let e = i.params.w;
    let mean = pow((lcd_cov.x + lcd_cov.y + lcd_cov.z) / 3.0, e);
    if (mean < 1.0e-5) {
        return DualOut(vec4<f32>(0.0), vec4<f32>(0.0));
    }
    let k = pow(lcd_cov.xyz, vec3<f32>(e)) / mean;
    return DualOut(vec4<f32>(c.rgb * k, c.a), vec4<f32>(c.a * k, c.a));
}
"#;
// Keep below the verbatim `r#"` arm so `split_once` extractors read the raw entry.
#[cfg(target_arch = "wasm32")]
pub const DUAL_ENTRY: &str = "struct DualOut{@location(0)@blend_src(0)color:vec4<f32>,@location(0)@blend_src(1)blend:vec4<f32>,}@fragment fn fs(i:Out)->DualOut{let c=fs_premul(i);if(lcd_cov.w==0.0){return DualOut(c,vec4<f32>(c.a));}let e=i.params.w;let mean=pow((lcd_cov.x+lcd_cov.y+lcd_cov.z)/3.0,e);if(mean<1.0e-5){return DualOut(vec4<f32>(0.0),vec4<f32>(0.0));}let k=pow(lcd_cov.xyz,vec3<f32>(e))/mean;return DualOut(vec4<f32>(c.rgb*k,c.a),vec4<f32>(c.a*k,c.a));}";

/// The original three kinds with precompiled DX12 fragments (`KIND_RECT`, `KIND_SHADOW`,
/// `KIND_GLYPH`): retained at length 3 for public `PINNED_KINDS` API stability.
pub const PINNED: [u32; 3] = [Kind::Rect.as_u32(), Kind::Shadow.as_u32(), Kind::Glyph.as_u32()];

/// Runtime pinned pipeline slots: 0=Rect, 1=Shadow, 2=Glyph (Windfoil), 3=Image,
/// 4=ImageFast, 5=GlyphAtlas (outline-free Classic), 6=Layer (outline-free Classic composite),
/// 7=Triangle (Windfoil DX12/Vulkan), 8=RectOpaque (write-only `blend: None`), 9=RectFast (blended
/// plain/circular-rounded rect), 10=LayerOpaque (write-only `blend: None`), 11=Gradient (Classic).
pub const PINNED_SLOTS: usize = 12;
pub const PINNED_SLOT_RECT: usize = 0;
pub const PINNED_SLOT_SHADOW: usize = 1;
pub const PINNED_SLOT_GLYPH: usize = 2;
pub const PINNED_SLOT_IMAGE: usize = 3;
pub const PINNED_SLOT_IMAGE_FAST: usize = 4;
pub const PINNED_SLOT_GLYPH_ATLAS: usize = 5;
pub const PINNED_SLOT_LAYER: usize = 6;
pub const PINNED_SLOT_TRIANGLE: usize = 7;
pub const PINNED_SLOT_RECT_OPAQUE: usize = 8;
pub const PINNED_SLOT_RECT_FAST: usize = 9;
pub const PINNED_SLOT_LAYER_OPAQUE: usize = 10;
pub const PINNED_SLOT_GRADIENT: usize = 11;

/// DX12 precompiled pinned fragment entry pairing its runtime pipeline slot with its shader
/// `Kind` discriminant, whether it compiles from outline-free Classic WGSL, and its `.dxbc`
/// filename tag. Keyed explicitly by slot rather than raw kind-as-index (`Kind::Triangle` is 6,
/// whereas slot 6 is `PINNED_SLOT_LAYER` and slot 5 is `PINNED_SLOT_GLYPH_ATLAS`).
#[cfg_attr(not(any(target_os = "windows", any(test, feature = "test-hooks"))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DxbcPinnedSpec {
    pub slot: usize,
    pub kind: u32,
    pub classic: bool,
    pub tag: &'static str,
}

/// Internal DX12 pinned fragment table in `uber.fs-*.dxbc` / `dxbc_pinned_hash.rs` order.
#[cfg_attr(not(any(target_os = "windows", any(test, feature = "test-hooks"))), allow(dead_code))]
pub const DXBC_PINNED: [DxbcPinnedSpec; 7] = [
    DxbcPinnedSpec { slot: PINNED_SLOT_RECT, kind: Kind::Rect.as_u32(), classic: false, tag: "k0" },
    DxbcPinnedSpec { slot: PINNED_SLOT_SHADOW, kind: Kind::Shadow.as_u32(), classic: false, tag: "k1" },
    DxbcPinnedSpec { slot: PINNED_SLOT_GLYPH, kind: Kind::Glyph.as_u32(), classic: false, tag: "k2" },
    DxbcPinnedSpec { slot: PINNED_SLOT_TRIANGLE, kind: Kind::Triangle.as_u32(), classic: false, tag: "k6" },
    DxbcPinnedSpec { slot: PINNED_SLOT_GLYPH_ATLAS, kind: Kind::Glyph.as_u32(), classic: true, tag: "k2-atlas" },
    DxbcPinnedSpec { slot: PINNED_SLOT_IMAGE, kind: Kind::Image.as_u32(), classic: true, tag: "k7" },
    DxbcPinnedSpec { slot: PINNED_SLOT_LAYER, kind: Kind::Layer.as_u32(), classic: true, tag: "k8" },
];

/// Primitive kinds compiled by `examples/regen_dxbc.rs`, in `DXBC_PINNED` order.
pub const DXBC_PINNED_KINDS: [u32; 7] = [
    DXBC_PINNED[0].kind,
    DXBC_PINNED[1].kind,
    DXBC_PINNED[2].kind,
    DXBC_PINNED[3].kind,
    DXBC_PINNED[4].kind,
    DXBC_PINNED[5].kind,
    DXBC_PINNED[6].kind,
];

const _: () = {
    let mut i = 0;
    while i < DXBC_PINNED.len() {
        let slot = DXBC_PINNED[i].slot;
        assert!(slot < PINNED_SLOTS);
        assert!(slot != PINNED_SLOT_IMAGE_FAST);
        assert!(slot != PINNED_SLOT_RECT_OPAQUE);
        assert!(slot != PINNED_SLOT_RECT_FAST && slot != PINNED_SLOT_LAYER_OPAQUE && slot != PINNED_SLOT_GRADIENT);
        let mut j = i + 1;
        while j < DXBC_PINNED.len() {
            assert!(DXBC_PINNED[j].slot != slot);
            assert!(DXBC_PINNED[j].kind != DXBC_PINNED[i].kind || DXBC_PINNED[j].classic != DXBC_PINNED[i].classic);
            j += 1;
        }
        i += 1;
    }
    assert!(PINNED_SLOT_TRIANGLE != Kind::Triangle.as_u32() as usize);
    assert!(PINNED_SLOT_IMAGE != Kind::Image.as_u32() as usize);
    assert!(PINNED_SLOT_LAYER != Kind::Layer.as_u32() as usize);
};

/// Specialized fast-path `Kind::Image` WGSL (`src/shaders/image_fast.wgsl`).
#[cfg(any(target_os = "windows", target_os = "android", target_os = "linux", any(test, feature = "test-hooks")))]
pub fn image_fast_wgsl() -> &'static str {
    #[cfg(any(feature = "uber-shaders", test))]
    rune_gpu::register_uber_shader_library();
    super::uber_wgsl::IMAGE_FAST
}

/// Write-only flat opaque `Kind::Rect` WGSL (`src/shaders/rect_opaque.wgsl`).
#[cfg(any(target_os = "windows", target_os = "android", target_os = "linux", any(test, feature = "test-hooks")))]
pub fn rect_opaque_wgsl() -> &'static str {
    #[cfg(any(feature = "uber-shaders", test))]
    rune_gpu::register_uber_shader_library();
    super::uber_wgsl::RECT_OPAQUE
}

/// Fast solid and circular-rounded `Kind::Rect` WGSL (`src/shaders/rect_fast.wgsl`).
#[cfg(any(target_os = "windows", target_os = "android", target_os = "linux", target_os = "macos", any(test, feature = "test-hooks")))]
pub fn rect_fast_wgsl() -> &'static str { super::uber_wgsl::RECT_FAST }

/// Whether Vulkan pinned pipelines compile asynchronously for this adapter (hardware Vulkan on
/// Android/Linux backed by `wgpu::PipelineCache`; skipped on CPU rasterizers and non-Vulkan).
#[cfg_attr(not(any(target_os = "android", target_os = "linux", any(test, feature = "test-hooks"))), allow(dead_code))]
pub const fn should_build_vulkan_pinned(backend: rune_gpu::Backend, device_type: rune_gpu::DeviceType) -> bool {
    matches!(backend, rune_gpu::Backend::Vulkan) && !matches!(device_type, rune_gpu::DeviceType::Cpu)
}

/// shader.wgsl's marker for the kind a fragment draws: -1, every kind.
const PINNED_OFF: &str = super::uber_wgsl::PINNED_OFF;

/// Windfoil's WGSL pinned to `kind` (shader.wgsl `fragment_kind`), or its pre-hashed
/// `"b3:<64-hex>"` sentinel on lean direct native builds. Vertex stage is unchanged.
pub fn pinned_wgsl(kind: u32) -> Option<String> {
    if let Some(sentinel) = super::uber_wgsl::pinned_windfoil_sentinel(kind) {
        return Some(sentinel.to_owned());
    }
    let windfoil = windfoil_wgsl();
    (windfoil.matches(PINNED_OFF).count() == 1).then(|| windfoil.replacen(PINNED_OFF, &format!("const PINNED_KIND: f32 = {kind}.0;"), 1))
}

/// Classic's WGSL (without `outline.wgsl` or binding 5) pinned to `kind`, for outline-free
/// atlas glyphs (DX12 and Vulkan) and non-glyph pinned pipelines (or its pre-hashed
/// `"b3:<64-hex>"` sentinel on lean direct native builds).
pub fn pinned_classic_wgsl(kind: u32) -> Option<String> {
    if let Some(sentinel) = super::uber_wgsl::pinned_classic_sentinel(kind) {
        return Some(sentinel.to_owned());
    }
    let classic = super::uber_wgsl::classic();
    (classic.matches(PINNED_OFF).count() == 1).then(|| classic.replacen(PINNED_OFF, &format!("const PINNED_KIND: f32 = {kind}.0;"), 1))
}

/// BLAKE3 of the WGSL for one [`DxbcPinnedSpec`] (`pinned_classic_wgsl` when `spec.classic`, else
/// `pinned_wgsl`, decoding `"b3:<64-hex>"` sentinels directly and normalizing `\r\n` to `\n`).
pub fn pinned_spec_wgsl_blake3(spec: DxbcPinnedSpec) -> Option<String> {
    let wgsl = if spec.classic { pinned_classic_wgsl(spec.kind) } else { pinned_wgsl(spec.kind) }?;
    if let Some(hex) = wgsl.strip_prefix("b3:") && hex.len() == 64 {
        return Some(hex.to_owned());
    }
    let lf = if wgsl.contains('\r') { wgsl.replace("\r\n", "\n") } else { wgsl };
    Some(rune_core::blake3::hash(lf.as_bytes()).to_hex().to_string())
}

/// outline.wgsl's switch for subpixel outline glyphs, off but in the subpixel variant.
const SUBPIXEL_OFF: &str = super::uber_wgsl::SUBPIXEL_OFF;

/// The subpixel variant's WGSL: Windfoil's, with subpixel outline coverage and its fragment
/// entry blending by a second output (or its pre-hashed `"b3:<64-hex>"` sentinel on lean direct
/// native builds). Only this variant pays for the three coverages.
pub fn dual_wgsl() -> Option<String> {
    if let Some(sentinel) = super::uber_wgsl::dual_sentinel() {
        return Some(sentinel.to_owned());
    }
    let windfoil = windfoil_wgsl();
    let marked = windfoil.matches(FS_ENTRY).count() == 1 && windfoil.matches(SUBPIXEL_OFF).count() == 1;
    marked.then(|| {
        let body = windfoil.replacen(FS_ENTRY, "fn fs_premul(i: Out) -> vec4<f32> {", 1)
            .replacen(SUBPIXEL_OFF, "const OUTLINE_SUBPIXEL: bool = true;", 1);
        ["enable dual_source_blending;\n", body.as_str(), "\n", DUAL_ENTRY].concat()
    })
}

/// Classic's bindings and the outline store's.
pub const fn windfoil_bind_entries() -> [rune_gpu::BindGroupLayoutEntry; 8] {
    let [a, b, c, d, e, plain, spatial] = metallib::uber_bind_entries();
    let outlines = rune_gpu::BindingType::Texture {
        sample_type: rune_gpu::TextureSampleType::Uint,
        view_dimension: rune_gpu::TextureViewDimension::D2,
        multisampled: false,
    };
    [
        a, b, c, d, e,
        rune_gpu::BindGroupLayoutEntry { binding: 5, visibility: rune_gpu::ShaderStages::FRAGMENT, ty: outlines, count: None },
        plain, spatial,
    ]
}

/// Windfoil's pipeline ABI, as `metallib::uber_abi_hash` hashes Classic's.
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub const fn windfoil_abi_hash() -> u64 {
    metallib::abi_hash_of(&windfoil_bind_entries())
}

/// Where a Windfoil shader came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The bytecode Rune ships for it (DXBC on Windows, a metallib on macOS).
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
    Precompiled,
    /// Its WGSL, compiled at run time.
    Compiled,
}

#[allow(clippy::large_enum_variant, reason = "made once per renderer and held for its life; the oversized arm is the whole outline store")]
pub enum Uber {
    /// shader.wgsl alone, and no outline store.
    Classic,
    /// shader.wgsl and outline.wgsl, with the outline store's texture and the atlas fill pass.
    Windfoil { source: Source, outlines: rune_staging::OwnedTexture, fill: fill::FillPass },
    /// Windfoil was asked for and couldn't be built: Classic from now on.
    Unavailable,
    /// Flat-core `rect_fast` + `glyph_compact_unfaded` only (when `uber-shaders` is disabled).
    FlatCore,
}

#[allow(clippy::large_enum_variant, reason = "one-shot: made, matched and dropped when Windfoil is built")]
pub enum Event {
    /// Text drew glyphs from outlines.
    OutlinesWanted,
    /// Windfoil's pipeline was built.
    Built { source: Source, outlines: rune_staging::OwnedTexture, fill: fill::FillPass },
    /// Windfoil's pipeline couldn't be built, and why.
    Refused(String),
}

#[derive(Debug, PartialEq)]
pub enum Effect {
    /// Build Windfoil's pipeline, and send `Built` or `Refused`.
    Build,
    /// Say why text falls back from outlines.
    Fallback(String),
}

impl Uber {
    pub fn step(&mut self, event: Event) -> Effects<Effect> {
        match (&*self, event) {
            (Uber::Classic, Event::OutlinesWanted) => Effects::one(Effect::Build),
            (Uber::Classic, Event::Built { source, outlines, fill }) => {
                *self = Uber::Windfoil { source, outlines, fill };
                Effects::none()
            }
            (Uber::Classic, Event::Refused(why)) => {
                *self = Uber::Unavailable;
                Effects::one(Effect::Fallback(why))
            }
            _ => Effects::none(),
        }
    }

    /// The outline store's texture, which Windfoil's bind groups hold.
    pub fn outlines(&self) -> Option<&rune_gpu::Texture> {
        match self {
            Uber::Windfoil { outlines, .. } => Some(outlines),
            Uber::Classic | Uber::Unavailable | Uber::FlatCore => None,
        }
    }

    /// What text can expect of outlines from this renderer.
    pub fn support(&self) -> rune_paint::atlas::OutlineSupport {
        match self {
            Uber::Classic => rune_paint::atlas::OutlineSupport::Untried,
            Uber::Windfoil { .. } => rune_paint::atlas::OutlineSupport::Drawn,
            Uber::Unavailable | Uber::FlatCore => rune_paint::atlas::OutlineSupport::Unavailable,
        }
    }
}

/// What building Windfoil needs from its renderer.
pub struct BuildContext<'a> {
    pub format: rune_gpu::TextureFormat,
    pub vertex_entry: &'static str,
    pub globals: &'a rune_gpu::Buffer,
    pub stand_in: &'a rune_gpu::Texture,
    pub image_sampler: &'a rune_gpu::Sampler,
}

/// A built Windfoil: its layouts, shader and frame pipeline.
pub struct Built {
    pub bind_layout: rune_gpu::BindGroupLayout,
    pub layout: rune_gpu::PipelineLayout,
    pub shader: Option<dxbc::Shaders>,
    pub pipeline: rune_gpu::RenderPipeline,
    pub source: Source,
}

/// What [`Renderer::build_windfoil`] makes beside the uber pipeline, from its pipeline layout,
/// bind group layout and shader. On Windows it runs on a thread of its own.
#[cfg(target_os = "windows")]
pub type With<'a> = dyn Fn(&rune_gpu::PipelineLayout, &rune_gpu::BindGroupLayout, &dxbc::Shaders) + Sync + 'a;
#[cfg(not(target_os = "windows"))]
pub type With<'a> = dyn Fn(&rune_gpu::PipelineLayout, &rune_gpu::BindGroupLayout, &dxbc::Shaders) + 'a;

/// `make`'s result, with `other` run too: on Windows on a thread of its own while `make` runs,
/// elsewhere after it. A DX12 driver compiles each pipeline when it's created, and the first
/// time a machine sees one that takes hundreds of milliseconds (Iris Xe: 341 ms for the uber
/// pipeline and 266 ms for the atlas fill's, one after the other, on the thread a window's GPU is
/// made on, so its first GPU frame waited for both). The thread runs at the caller's priority.
/// `RUNE_GPU_PIPELINES=serial` makes them one after the other, as before.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn beside<T>(other: impl FnOnce() + Send, make: impl FnOnce() -> T) -> T {
    use rune_win32::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, SetThreadPriority};
    static SERIAL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // A slot the thread empties: when it can't start, `other` is still here to run.
    let other = std::sync::Mutex::new(Some(other));
    let take = || other.lock().unwrap_or_else(|e| e.into_inner()).take();
    if *SERIAL.get_or_init(|| rune_core::env::var("RUNE_GPU_PIPELINES").is_some_and(|v| v == "serial")) {
        let made = make();
        if let Some(other) = take() { other(); }
        return made;
    }
    // SAFETY: this thread's pseudo-handle.
    let priority = unsafe { GetThreadPriority(GetCurrentThread()) };
    #[cfg(any(test, feature = "test-hooks"))]
    let dxbc_force = dxbc::forced_override();
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().name("rune-gpu-pipeline".into()).spawn_scoped(scope, || {
            // SAFETY: this thread's pseudo-handle; a priority another thread of this process has.
            unsafe { SetThreadPriority(GetCurrentThread(), priority) };
            #[cfg(any(test, feature = "test-hooks"))]
            if let Some(enabled) = dxbc_force {
                dxbc::with_dxbc_enabled(enabled, || if let Some(other) = take() { other(); });
                return;
            }
            if let Some(other) = take() { other(); }
        });
        let made = make();
        match thread.map(std::thread::ScopedJoinHandle::join) {
            Ok(Err(panic)) => std::panic::resume_unwind(panic),
            Ok(Ok(())) => {}
            Err(_) => if let Some(other) = take() { other(); },
        }
        made
    })
}

#[cfg(not(target_os = "windows"))]
fn beside<T>(other: impl FnOnce(), make: impl FnOnce() -> T) -> T {
    let made = make();
    other();
    made
}

impl Renderer {
    /// Which uber shader draws, for diagnostics: `classic`, `windfoil (precompiled)`,
    /// `windfoil (compiled)` or `unavailable` (Windfoil couldn't be built).
    #[doc(hidden)]
    pub fn uber_shader(&self) -> &'static str {
        match self.uber {
            Uber::Classic => "classic",
            Uber::Windfoil { source: Source::Precompiled, .. } => "windfoil (precompiled)",
            Uber::Windfoil { source: Source::Compiled, .. } => "windfoil (compiled)",
            Uber::Unavailable => "unavailable",
            Uber::FlatCore => "flat-core",
        }
    }

    /// Tells `atlas` what this renderer does with outlines (`text::outline::Support`) before it
    /// first draws, so the first frame's glyph masks are queued for the GPU fill rather than
    /// filled on the CPU. `prepare` tells it again every frame.
    pub fn attach_text(&self, atlas: &mut dyn GlyphAtlas) {
        if self.retains_cpu_outlines() {
            atlas.ensure_cpu_outlines();
        }
        atlas
            .outlines_mut()
            .set_support(self.effective_outline_support(self.uploads.retain_cpu_for_handover));
        atlas.outlines_mut().limit_rows(self.max_texture_dim);
    }

    /// Marks Windfoil permanently unavailable on a Classic renderer after an external link check
    /// rejected it, leaving the renderer in [`Uber::Unavailable`] (`Support::Unavailable`).
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
    #[cfg_attr(all(target_arch = "wasm32", not(feature = "webgl")), allow(dead_code))]
    pub fn mark_windfoil_unavailable(&mut self) {
        debug_assert!(
            !matches!(self.uber, Uber::Windfoil { .. }),
            "cannot mark Windfoil unavailable on a Windfoil renderer",
        );
        if matches!(self.uber, Uber::Classic) {
            self.uber = Uber::Unavailable;
        }
    }

    /// Steps the shader machine `state` on `event`, carrying out each effect (building Windfoil
    /// feeds `Built` or `Refused` back in) until none is left; with the Windfoil pipeline it
    /// built on the way, if it built one.
    fn run(device: &rune_gpu::Device, cx: &BuildContext<'_>, state: &mut Uber, event: Event) -> Option<Built> {
        let mut built = None;
        let mut queue: Vec<Effect> = state.step(event).into_iter().collect();
        while let Some(effect) = queue.pop() {
            match effect {
                Effect::Build => {
                    use super::pipelines::cache;
                    let outlines = rune_staging::OwnedTexture::from(Self::outline_texture(device, outlines::MIN_ROWS));

                    #[cfg(any(test, feature = "test-hooks"))]
                    let refuse_windfoil = super::shader_check::refuse_windfoil();
                    #[cfg(not(any(test, feature = "test-hooks")))]
                    let refuse_windfoil = false;
                    let uber_key = cache::UberKey::Windfoil { precompiled: cache::windfoil_precompiled() };
                    let pipe_key = cache::UberPipelineKey {
                        uber: uber_key,
                        format: cx.format,
                        vertex_entry: cx.vertex_entry,
                        blend: Blend::SourceOver,
                    };
                    let device_cache = (cx.vertex_entry == "vs" && !refuse_windfoil)
                        .then(|| cache::for_device(device))
                        .flatten();
                    if let Some(c) = &device_cache
                        && let Some(cached) = c.get_uber(uber_key)
                    {
                        let mut shader = cached.shader;
                        let uber_pipe = match c.get_uber_pipeline(pipe_key) {
                            Some(p) => Ok(p),
                            None => super::shader_check::checked_sync(device, || {
                                Self::build_uber_pipeline_lazy(device, uber_key, &cached.layout, &mut shader, cx.format, cx.vertex_entry, Blend::SourceOver)
                            })
                            .map(|(p, rebuilt)| {
                                if rebuilt && let Some(s) = &shader {
                                    c.set_uber_shader(uber_key, s.clone());
                                }
                                c.put_uber_pipeline(pipe_key, p.clone());
                                p
                            })
                            .map_err(String::from),
                        };
                        let next = match uber_pipe {
                            Ok(pipeline) => {
                                // FillPass stays lazy until the first pending outline fill arrives.
                                let fill = fill::FillPass::lazy();
                                let event = Event::Built { source: cached.source, outlines, fill };
                                let built_val = Built {
                                    bind_layout: cached.bind_layout,
                                    layout: cached.layout,
                                    shader,
                                    pipeline,
                                    source: cached.source,
                                };
                                #[cfg(any(target_os = "linux", target_os = "android", target_os = "windows"))]
                                Self::warm_fill_pipeline_async(device, &device_cache, uber_key, &built_val);
                                built = Some(built_val);
                                event
                            }
                            Err(why) => Event::Refused(why),
                        };
                        queue.extend(state.step(next));
                        continue;
                    }

                    // Build Windfoil before Frame 1 while keeping FillPass GPU buffers lazy; on
                    // cold Linux/Android hardware Vulkan, overlap gated fill-PSO warmup with the
                    // main color pipeline build (warm launches warm asynchronously afterward).
                    #[cfg(any(target_os = "linux", target_os = "android"))]
                    let (built_res, fill_approval) = Self::build_windfoil_for_run(device, &device_cache, uber_key, cx.format, cx.vertex_entry);
                    #[cfg(not(any(target_os = "linux", target_os = "android")))]
                    let built_res = Self::build_windfoil_only(device, cx.format, cx.vertex_entry);
                    let next = match built_res {
                        Ok(b) => {
                            let fill = fill::FillPass::lazy();
                            if let Some(c) = &device_cache {
                                c.put_uber(uber_key, cache::CachedUber {
                                    bind_layout: b.bind_layout.clone(),
                                    layout: b.layout.clone(),
                                    shader: b.shader.clone(),
                                    source: b.source,
                                });
                                c.put_uber_pipeline(pipe_key, b.pipeline.clone());
                            }
                            #[cfg(any(target_os = "linux", target_os = "android"))]
                            if let Some(g) = fill_approval { g.approve(); }
                            #[cfg(any(target_os = "linux", target_os = "android", target_os = "windows"))]
                            Self::warm_fill_pipeline_async(device, &device_cache, uber_key, &b);
                            let event = Event::Built { source: b.source, outlines, fill };
                            built = Some(b);
                            event
                        }
                        Err(why) => {
                            #[cfg(any(target_os = "linux", target_os = "android"))]
                            drop(fill_approval);
                            Event::Refused(why)
                        }
                    };
                    queue.extend(state.step(next));
                }
                Effect::Fallback(why) => {
                    let msg = format!("glyphs can't draw from outlines here ({why}); text draws from the atlas alone");
                    rune_core::eprintln_lossy!("rune: {msg}");
                    rune_core::diagnostic::emit(
                        rune_core::diagnostic::DiagnosticSubsystem::Shader,
                        rune_core::diagnostic::DiagnosticSeverity::Degraded,
                        rune_core::diagnostic::DiagnosticCode::ShaderTextFallback,
                        None,
                        &msg,
                    );
                }
            }
        }
        built
    }
    /// Cold-builds Windfoil on Linux/Android, launching gated `Kind::Glyph`-specialized `R8Unorm`
    /// fill warmup ahead of the main color pipeline when hardware Vulkan has no loaded disk cache.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn build_windfoil_for_run(
        device: &rune_gpu::Device,
        device_cache: &Option<super::pipelines::cache::CacheHandle>,
        uber_key: super::pipelines::cache::UberKey,
        format: rune_gpu::TextureFormat,
        vertex_entry: &'static str,
    ) -> (Result<Built, String>, Option<super::pipelines::cache::fill_coord::FillApprovalGuard>) {
        let Some(c) = device_cache.as_ref().filter(|c| {
            let info = device.adapter_info();
            should_build_vulkan_pinned(info.backend, info.device_type)
                && !super::pipelines::cache::disk::has_loaded_disk_cache(device)
                && c.get_fill_pipeline(uber_key).is_none()
        }) else {
            return (Self::build_windfoil_only(device, format, vertex_entry), None);
        };
        let bind_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor { label: None, entries: &windfoil_bind_entries() });
        let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&bind_layout)], immediate_size: 0 });
        let shader = match super::shader_check::checked_sync(device, || dxbc::Shaders::from_wgsl(device, Some("uber"), windfoil_wgsl())) {
            Ok(s) => s,
            Err(e) => return (Err(e.into()), None),
        };
        let approval = c.submit_fill_pipeline_warmup_early(uber_key, device.clone(), layout.clone(), shader.clone());
        let res = super::shader_check::checked_sync(device, || Self::pipeline(device, &layout, &shader, format, vertex_entry, Blend::SourceOver))
            .map(|pipeline| Built { bind_layout, layout, shader: Some(shader), pipeline, source: Source::Compiled })
            .map_err(Into::into);
        (res, approval)
    }

    /// Submits background `R8Unorm` fill-pipeline compilation on Linux/Android hardware Vulkan so
    /// the fill PSO warms concurrently alongside Frame 1 while `FillPass` GPU buffers stay lazy.
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "windows"))]
    fn warm_fill_pipeline_async(
        device: &rune_gpu::Device,
        device_cache: &Option<super::pipelines::cache::CacheHandle>,
        uber_key: super::pipelines::cache::UberKey,
        built: &Built,
    ) {
        let Some(c) = device_cache else { return };
        if c.get_fill_pipeline(uber_key).is_some() {
            return;
        }
        let Some(shader) = built.shader.as_ref() else { return };
        let info = device.adapter_info();
        if !super::pipelines::cache::fill_coord::should_warm_fill_pipeline(info.backend, info.device_type) {
            return;
        }
        c.submit_fill_pipeline_warmup(
            uber_key,
            device.clone(),
            built.layout.clone(),
            shader.clone(),
        );
    }

    /// A new renderer's shader machine, asked for Windfoil at once.
    pub fn start_windfoil(device: &rune_gpu::Device, cx: &BuildContext<'_>) -> (Uber, Option<Built>) {
        #[cfg(not(any(feature = "uber-shaders", test)))]
        { let _ = (device, cx); (Uber::FlatCore, None) }
        #[cfg(any(feature = "uber-shaders", test))]
        { register_windfoil_render(); let mut state = Uber::Classic; let built = Self::run(device, cx, &mut state, Event::OutlinesWanted); (state, built) }
    }

    /// Steps this renderer's shader machine on `event`, adopting any Windfoil pipeline it builds
    /// without rebinding existing resources yet. Callers must finish any atlas page replacements
    /// and run [`Self::rebind_all`] before drawing or diffing against the adopted shader.
    pub(crate) fn select_without_rebind(&mut self, device: &rune_gpu::Device, event: Event) -> bool {
        let cx = BuildContext {
            format: self.format,
            vertex_entry: self.vertex_entry,
            globals: &self.globals,
            stand_in: &self.stand_in,
            image_sampler: &self.image_sampler,
        };
        if let Some(built) = Self::run(device, &cx, &mut self.uber, event) {
            self.adopt(device, built);
            return true;
        }
        false
    }

    /// Adopts Windfoil when `atlas` carries outline records, replaces the final surviving atlas
    /// page set first, bumps secondary glyph versions, runs one [`Self::rebind_all`] sweep, and
    /// invalidates `atlas`. Returns `(adopted, glyph_dropped_or_replaced, atlas_changed)`.
    pub(crate) fn adopt_windfoil_for_atlas(&mut self, device: &rune_gpu::Device, atlas: &mut dyn GlyphAtlas) -> (bool, bool, bool) {
        #[cfg(not(any(feature = "uber-shaders", test)))]
        { let _ = (device, atlas); (false, false, false) }
        #[cfg(any(feature = "uber-shaders", test))]
        {
            #[cfg(target_os = "android")]
            if matches!(self.uber, Uber::Classic) {
                return if self.first_frame_submitted() && self.has_cached_windfoil_ready() { self.try_adopt_warmed_windfoil(device, atlas) } else { (false, false, false) };
            }
            if !atlas.outlines().has_records() { return (false, false, false); }
            register_windfoil_render();
            super::outlines::windfoil_hooks().map_or((false, false, false), |h| (h.adopt_windfoil_for_atlas)(self, device, atlas))
        }
    }

    pub(crate) fn adopt_windfoil_for_atlas_impl(
        &mut self,
        device: &rune_gpu::Device,
        atlas: &mut dyn GlyphAtlas,
    ) -> (bool, bool, bool) {
        windfoil_warm::adopt_windfoil_preserving_atlas(self, device, atlas)
    }

    /// Steps this renderer's shader machine on `event`, taking any Windfoil pipeline it builds;
    /// whether it took one (the caller then makes its atlas pages ones the GPU can fill).
    pub fn select(&mut self, device: &rune_gpu::Device, event: Event) -> bool {
        #[cfg(not(any(feature = "uber-shaders", test)))]
        { let _ = (device, event); false }
        #[cfg(any(feature = "uber-shaders", test))]
        {
            if matches!(event, Event::OutlinesWanted) { register_windfoil_render(); }
            if self.select_without_rebind(device, event) { self.rebind_all(device); return true; }
            false
        }
    }

    /// Windfoil's layouts, shader and pipeline for `format`, from the shipped bytecode where it
    /// matches, else from WGSL; an error where neither builds. `with` makes what else draws with
    /// that shader and layout (the atlas fill pass's pipeline) while the pipeline is made
    /// ([`beside`]); it runs again for each shader tried.
    pub fn build_windfoil(device: &rune_gpu::Device, format: rune_gpu::TextureFormat, vertex_entry: &'static str, with: &With<'_>) -> Result<Built, String> {
        #[cfg(not(any(feature = "uber-shaders", test)))]
        { let _ = (device, format, vertex_entry, with); Err("uber shaders disabled; enable `uber-shaders`".into()) }
        #[cfg(any(feature = "uber-shaders", test))]
        { register_windfoil_render(); Self::build_windfoil_with(device, format, vertex_entry, Some(with)) }
    }

    pub(super) fn build_windfoil_only(device: &rune_gpu::Device, format: rune_gpu::TextureFormat, vertex_entry: &'static str) -> Result<Built, String> {
        Self::build_windfoil_with(device, format, vertex_entry, None)
    }

    fn build_windfoil_with(device: &rune_gpu::Device, format: rune_gpu::TextureFormat, vertex_entry: &'static str, with: Option<&With<'_>>) -> Result<Built, String> {
        #[cfg(any(test, feature = "test-hooks"))]
        if super::shader_check::refuse_windfoil() {
            return Err("windfoil shader refused by test hook".into());
        }
        let bind_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor { label: None, entries: &windfoil_bind_entries() });
        let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&bind_layout)], immediate_size: 0 });
        let make_pipeline = |shader: &dxbc::Shaders| match with {
            Some(with) => beside(|| with(&layout, &bind_layout, shader), || Self::pipeline(device, &layout, shader, format, vertex_entry, Blend::SourceOver)),
            None => Self::pipeline(device, &layout, shader, format, vertex_entry, Blend::SourceOver),
        };
        #[cfg(target_os = "windows")]
        if let Some((shader, pipeline)) = dxbc::uber(device, make_pipeline) {
            return Ok(Built { bind_layout, layout, shader: Some(shader), pipeline, source: Source::Precompiled });
        }
        #[cfg(target_os = "macos")]
        if let Some((shader, pipeline)) = windfoil_metallib::load(device, make_pipeline) {
            return Ok(Built { bind_layout, layout, shader: Some(dxbc::Shaders::one(shader)), pipeline, source: Source::Precompiled });
        }
        let (shader, pipeline) = dxbc::compile_windfoil(device, windfoil_wgsl(), make_pipeline)?;
        Ok(Built { bind_layout, layout, shader: Some(shader), pipeline, source: Source::Compiled })
    }

    /// Compiles the pipeline pinned to `KIND_*` `kind` (`pinned_wgsl`) from WGSL now, so wgpu logs
    /// its HLSL (`regen_dxbc`): it bypasses the shipped bytecode.
    #[doc(hidden)]
    pub fn compile_pinned_now(&mut self, device: &rune_gpu::Device, kind: u32) -> Result<(), String> {
        let wgsl = pinned_wgsl(kind).ok_or("shader.wgsl's PINNED_KIND moved")?;
        let (layout, format, entry) = (self.layout.clone(), self.format, self.vertex_entry);
        compile(device, &wgsl, |shader| Self::pipeline(device, &layout, shader, format, entry, Blend::SourceOver))?;
        Ok(())
    }

    /// Compiles the outline-free Classic pipeline pinned to `KIND_*` `kind` (`pinned_classic_wgsl`)
    /// from WGSL against this renderer's layout now, so wgpu logs its HLSL (`regen_dxbc`).
    #[doc(hidden)]
    pub fn compile_pinned_classic_now(&mut self, device: &rune_gpu::Device, kind: u32) -> Result<(), String> {
        let wgsl = pinned_classic_wgsl(kind).ok_or("shader.wgsl's PINNED_KIND moved")?;
        let (layout, format, entry) = (self.layout.clone(), self.format, self.vertex_entry);
        compile(device, &wgsl, |shader| Self::pipeline(device, &layout, shader, format, entry, Blend::SourceOver))?;
        Ok(())
    }

    /// Takes `built` as the renderer's shader: every pipeline again from it. Bind groups follow
    /// once the outline texture exists (`rebind_all`).
    fn adopt(&mut self, device: &rune_gpu::Device, built: Built) {
        self.uber_key = super::pipelines::cache::UberKey::Windfoil {
            precompiled: super::pipelines::cache::windfoil_precompiled(),
        };
        self.bind_layout = built.bind_layout;
        self.layout = built.layout;
        self.shader = built.shader;
        self.pipeline = built.pipeline;
        for index in 0..self.extra.len() {
            let format = self.extra[index].0;
            self.extra[index].1 = self.cached_uber_pipeline(device, format, self.vertex_entry, Blend::SourceOver);
        }
        self.shader_changed(device);
        // Built on the old bind layout; made again at the next backdrop blur and subpixel frame.
        self.layers.clear_blend_and_affine();
        self.backdrop_blur = None;
        self.reset_lcd();
        self.rebind_compact_glyphs_for_uber(device);
        // The pinned pipelines again from the new shader once Frame 1 has submitted (avoiding
        // background PSO mutex contention during Frame 1).
        self.pinned_extra.clear();
        if self.first_frame_submitted() {
            self.start_pinned(device);
        } else {
            self.pinned = None;
            self.pinned_building.cancel_active();
            #[cfg(any(target_os = "android", target_os = "linux"))]
            self.pinned_building.demand.reset_uber();
        }
    }
}

/// `wgsl`'s module and pipeline, compiled now, or the error the device reported.
fn compile(device: &rune_gpu::Device, wgsl: &str, make_pipeline: impl FnOnce(&dxbc::Shaders) -> rune_gpu::RenderPipeline) -> Result<(dxbc::Shaders, rune_gpu::RenderPipeline), String> {
    super::shader_check::checked_sync(device, || {
        let shader = dxbc::Shaders::from_wgsl(device, Some("uber"), wgsl);
        let pipeline = make_pipeline(&shader);
        (shader, pipeline)
    })
    .map_err(Into::into)
}

/// Like [`compile`], without registering `uber_*` archives (for `FLAT_CORE_ARCHIVE` shaders
/// such as `rect_fast.wgsl`).
#[cfg(any(target_os = "windows", target_os = "android", target_os = "linux", target_os = "macos", not(any(feature = "uber-shaders", test))))]
pub(crate) fn compile_flat(device: &rune_gpu::Device, wgsl: &str, make_pipeline: impl FnOnce(&dxbc::Shaders) -> rune_gpu::RenderPipeline) -> Result<(dxbc::Shaders, rune_gpu::RenderPipeline), super::shader_check::ShaderError> {
    super::shader_check::checked_sync(device, || {
        let shader = dxbc::Shaders::from_flat_wgsl(device, Some("rect fast"), wgsl);
        let pipeline = make_pipeline(&shader);
        (shader, pipeline)
    })
}
