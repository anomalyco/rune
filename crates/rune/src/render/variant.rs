//! Which uber shader a renderer draws with, as a state machine ([`Uber`]).
//!
//! `Classic` is shader.wgsl alone, the shader every renderer drew before glyphs could draw from
//! their outlines: its WGSL, layout and precompiled libraries are unchanged, so a Mac that keeps
//! the default text path draws exactly what it drew before. `Windfoil` is shader.wgsl with
//! outline.wgsl, whose glyphs can also draw from the outline store (binding 4). Renderers start
//! with Windfoil except on macOS; a Classic renderer
//! builds Windfoil the first time text asks for outlines. A Windfoil that can't be built leaves
//! the renderer Classic for good (`Unavailable`), and text falls back to its other rasterisers.

use super::instance::shader_consts;
use super::*;
use crate::machine::Effects;

const _: () = {
    assert!(shader_consts::PINNED_KIND < 0.0);
    assert!(!shader_consts::OUTLINE_SUBPIXEL);
    // Keep `crates/rune/build.rs`'s `PINNED_KINDS` table locked to `Kind` discriminants.
    assert!(Kind::Rect.as_u8() == 0 && Kind::Shadow.as_u8() == 1 && Kind::Glyph.as_u8() == 2);
};

/// Windfoil's WGSL: shader.wgsl with outline.wgsl's glyph branch, joined when Rune builds
/// (`build.rs`, render/uber_wgsl.rs).
pub(crate) fn windfoil_wgsl() -> &'static str {
    super::uber_wgsl::windfoil()
}

/// Windfoil's fragment entry, which the subpixel variant renames for its own entry to call.
const FS_ENTRY: &str = shader_consts::FS_ENTRY_DECL;
/// Mean subpixel coverage floor below which dual-source text emits zero (`DUAL_ENTRY`).
pub(super) const LCD_MEAN_EPSILON: f32 = 1.0e-5;
pub(super) const DUAL_ENTRY: &str = r#"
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

/// The kinds with precompiled DX12 fragments (`KIND_RECT`, `KIND_SHADOW`, `KIND_GLYPH`):
/// what most of a frame's fragments draw.
pub(crate) const PINNED: [u32; 3] = [Kind::Rect.as_u32(), Kind::Shadow.as_u32(), Kind::Glyph.as_u32()];

/// Runtime pinned pipeline slots: 0=Rect, 1=Shadow, 2=Glyph (Windfoil), 3=Image,
/// 4=ImageFast, 5=GlyphAtlas (outline-free Classic), 6=Layer (outline-free Classic composite).
pub(super) const PINNED_SLOTS: usize = 7;
pub(super) const PINNED_SLOT_RECT: usize = 0;
pub(super) const PINNED_SLOT_SHADOW: usize = 1;
pub(super) const PINNED_SLOT_GLYPH: usize = 2;
pub(super) const PINNED_SLOT_IMAGE: usize = 3;
pub(super) const PINNED_SLOT_IMAGE_FAST: usize = 4;
pub(super) const PINNED_SLOT_GLYPH_ATLAS: usize = 5;
pub(super) const PINNED_SLOT_LAYER: usize = 6;

/// Specialized fast-path `Kind::Image` WGSL (`src/shaders/image_fast.wgsl`).
#[cfg(any(target_os = "android", target_os = "linux", test))]
pub(crate) fn image_fast_wgsl() -> &'static str { super::uber_wgsl::IMAGE_FAST }

/// Whether Vulkan pinned pipelines compile asynchronously for this adapter (hardware Vulkan on
/// Android/Linux backed by `wgpu::PipelineCache`; skipped on CPU rasterizers and non-Vulkan).
#[cfg_attr(not(any(target_os = "android", target_os = "linux", test)), allow(dead_code))]
pub(super) const fn should_build_vulkan_pinned(backend: wgpu::Backend, device_type: wgpu::DeviceType) -> bool {
    matches!(backend, wgpu::Backend::Vulkan) && !matches!(device_type, wgpu::DeviceType::Cpu)
}

/// shader.wgsl's marker for the kind a fragment draws: -1, every kind.
const PINNED_OFF: &str = shader_consts::PINNED_KIND_OFF_DECL;

/// Windfoil's WGSL pinned to `kind` (shader.wgsl `fragment_kind`). Vertex stage is unchanged.
pub(crate) fn pinned_wgsl(kind: u32) -> Option<String> {
    let windfoil = windfoil_wgsl();
    (windfoil.matches(PINNED_OFF).count() == 1).then(|| windfoil.replacen(PINNED_OFF, &format!("const PINNED_KIND: f32 = {kind}.0;"), 1))
}

/// Classic's WGSL (without `outline.wgsl` or binding 5) pinned to `kind`, for outline-free Vulkan
/// atlas glyphs and non-glyph pinned pipelines.
#[cfg(any(target_os = "android", target_os = "linux", test))]
pub(crate) fn pinned_classic_wgsl(kind: u32) -> Option<String> {
    let classic = super::uber_wgsl::classic();
    (classic.matches(PINNED_OFF).count() == 1).then(|| classic.replacen(PINNED_OFF, &format!("const PINNED_KIND: f32 = {kind}.0;"), 1))
}

/// outline.wgsl's switch for subpixel outline glyphs, off but in the subpixel variant.
const SUBPIXEL_OFF: &str = shader_consts::OUTLINE_SUBPIXEL_OFF_DECL;

/// The subpixel variant's WGSL: Windfoil's, with subpixel outline coverage and its fragment
/// entry blending by a second output. Only this variant pays for the three coverages.
pub(super) fn dual_wgsl() -> Option<String> {
    let windfoil = windfoil_wgsl();
    let marked = windfoil.matches(FS_ENTRY).count() == 1 && windfoil.matches(SUBPIXEL_OFF).count() == 1;
    marked.then(|| {
        let body = windfoil.replacen(FS_ENTRY, "fn fs_premul(i: Out) -> vec4<f32> {", 1)
            .replacen(SUBPIXEL_OFF, "const OUTLINE_SUBPIXEL: bool = true;", 1);
        format!("enable dual_source_blending;\n{body}\n{DUAL_ENTRY}")
    })
}

/// Windfoil's subpixel pipeline for the window, built the first frame text draws subpixel masks
/// (`FontSmoothing::WindfoilRgb`, `ClearType`) on a Windfoil renderer whose device blends by a
/// second output. Layers keep the plain pipeline, so text in them draws grayscale.
pub(super) enum Lcd {
    Unbuilt,
    /// No shipped bytecode takes it here, so its WGSL compiles on a thread of its own (FXC takes
    /// about a minute for it on a Windows laptop) and subpixel text draws grayscale meanwhile.
    #[cfg(not(target_arch = "wasm32"))]
    Building(std::sync::mpsc::Receiver<Result<wgpu::RenderPipeline, String>>),
    Built(wgpu::RenderPipeline),
    /// It can't be built here: subpixel text draws grayscale from now on.
    Refused,
}

/// Classic's bindings and the outline store's.
pub(crate) const fn windfoil_bind_entries() -> [wgpu::BindGroupLayoutEntry; 6] {
    let [a, b, c, d, e] = metallib::uber_bind_entries();
    let outlines = wgpu::BindingType::Texture {
        sample_type: wgpu::TextureSampleType::Uint,
        view_dimension: wgpu::TextureViewDimension::D2,
        multisampled: false,
    };
    [a, b, c, d, e, wgpu::BindGroupLayoutEntry { binding: 5, visibility: wgpu::ShaderStages::FRAGMENT, ty: outlines, count: None }]
}

/// Windfoil's pipeline ABI, as `metallib::uber_abi_hash` hashes Classic's.
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) const fn windfoil_abi_hash() -> u64 {
    metallib::abi_hash_of(&windfoil_bind_entries())
}

/// Where a Windfoil shader came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    /// The bytecode Rune ships for it (DXBC on Windows, a metallib on macOS).
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
    Precompiled,
    /// Its WGSL, compiled at run time.
    Compiled,
}

#[allow(clippy::large_enum_variant, reason = "made once per renderer and held for its life; the oversized arm is the whole outline store")]
pub(super) enum Uber {
    /// shader.wgsl alone, and no outline store.
    Classic,
    /// shader.wgsl and outline.wgsl, with the outline store's texture and the atlas fill pass.
    Windfoil { source: Source, outlines: wgpu::Texture, fill: fill::FillPass },
    /// Windfoil was asked for and couldn't be built: Classic from now on.
    Unavailable,
}

#[allow(clippy::large_enum_variant, reason = "one-shot: made, matched and dropped when Windfoil is built")]
pub(super) enum Event {
    /// Text drew glyphs from outlines.
    OutlinesWanted,
    /// Windfoil's pipeline was built.
    Built { source: Source, outlines: wgpu::Texture, fill: fill::FillPass },
    /// Windfoil's pipeline couldn't be built, and why.
    Refused(String),
}

#[derive(Debug, PartialEq)]
pub(super) enum Effect {
    /// Build Windfoil's pipeline, and send `Built` or `Refused`.
    Build,
    /// Say why text falls back from outlines.
    Fallback(String),
}

impl Uber {
    pub(super) fn step(&mut self, event: Event) -> Effects<Effect> {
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
    pub(super) fn outlines(&self) -> Option<&wgpu::Texture> {
        match self {
            Uber::Windfoil { outlines, .. } => Some(outlines),
            Uber::Classic | Uber::Unavailable => None,
        }
    }

    /// What text can expect of outlines from this renderer.
    pub(super) fn support(&self) -> crate::text::outline::Support {
        match self {
            Uber::Classic => crate::text::outline::Support::Untried,
            Uber::Windfoil { .. } => crate::text::outline::Support::Drawn,
            Uber::Unavailable => crate::text::outline::Support::Unavailable,
        }
    }
}

/// What building Windfoil needs from its renderer.
pub(super) struct BuildContext<'a> {
    pub format: wgpu::TextureFormat,
    pub vertex_entry: &'static str,
    pub globals: &'a wgpu::Buffer,
    pub stand_in: &'a wgpu::Texture,
    pub image_sampler: &'a wgpu::Sampler,
}

/// A built Windfoil: its layouts, shader and frame pipeline.
pub(super) struct Built {
    pub bind_layout: wgpu::BindGroupLayout,
    pub layout: wgpu::PipelineLayout,
    pub shader: Option<dxbc::Shaders>,
    pub pipeline: wgpu::RenderPipeline,
    pub source: Source,
}

/// What [`Renderer::build_windfoil`] makes beside the uber pipeline, from its pipeline layout,
/// bind group layout and shader. On Windows it runs on a thread of its own.
#[cfg(target_os = "windows")]
pub(super) type With<'a> = dyn Fn(&wgpu::PipelineLayout, &wgpu::BindGroupLayout, &dxbc::Shaders) + Sync + 'a;
#[cfg(not(target_os = "windows"))]
pub(super) type With<'a> = dyn Fn(&wgpu::PipelineLayout, &wgpu::BindGroupLayout, &dxbc::Shaders) + 'a;

/// `make`'s result, with `other` run too: on Windows on a thread of its own while `make` runs,
/// elsewhere after it. A DX12 driver compiles each pipeline when it's created, and the first
/// time a machine sees one that takes hundreds of milliseconds (Iris Xe: 341 ms for the uber
/// pipeline and 266 ms for the atlas fill's, one after the other, on the thread a window's GPU is
/// made on, so its first GPU frame waited for both). The thread runs at the caller's priority.
/// `RUNE_GPU_PIPELINES=serial` makes them one after the other, as before.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn beside<T>(other: impl FnOnce() + Send, make: impl FnOnce() -> T) -> T {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, SetThreadPriority};
    static SERIAL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // A slot the thread empties: when it can't start, `other` is still here to run.
    let other = std::sync::Mutex::new(Some(other));
    let take = || other.lock().unwrap_or_else(|e| e.into_inner()).take();
    if *SERIAL.get_or_init(|| crate::env::var("RUNE_GPU_PIPELINES").is_some_and(|v| v == "serial")) {
        let made = make();
        if let Some(other) = take() { other(); }
        return made;
    }
    // SAFETY: this thread's pseudo-handle.
    let priority = unsafe { GetThreadPriority(GetCurrentThread()) };
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().name("rune-gpu-pipeline".into()).spawn_scoped(scope, || {
            // SAFETY: this thread's pseudo-handle; a priority another thread of this process has.
            unsafe { SetThreadPriority(GetCurrentThread(), priority) };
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
        }
    }

    /// Tells `atlas` what this renderer does with outlines (`text::outline::Support`) before it
    /// first draws, so the first frame's glyph masks are queued for the GPU fill rather than
    /// filled on the CPU. `prepare` tells it again every frame.
    pub fn attach_text(&self, atlas: &mut Atlas) {
        atlas.outlines.set_support(self.uber.support());
        atlas.outlines.limit_rows(self.max_texture_dim);
    }

    /// Marks Windfoil permanently unavailable on a Classic renderer after an external link check
    /// rejected it, leaving the renderer in [`Uber::Unavailable`] (`Support::Unavailable`).
    #[cfg(any(target_arch = "wasm32", test))]
    #[cfg_attr(all(target_arch = "wasm32", not(feature = "webgl")), allow(dead_code))]
    pub(crate) fn mark_windfoil_unavailable(&mut self) {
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
    fn run(device: &wgpu::Device, cx: &BuildContext<'_>, state: &mut Uber, event: Event) -> Option<Built> {
        let mut built = None;
        let mut queue: Vec<Effect> = state.step(event).into_iter().collect();
        while let Some(effect) = queue.pop() {
            match effect {
                Effect::Build => {
                    use super::pipelines::cache;
                    let outlines = Self::outline_texture(device, outlines::MIN_ROWS);

                    #[cfg(test)]
                    let refuse_windfoil = super::shader_check::refuse_windfoil();
                    #[cfg(not(test))]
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
                                let fill_pipe = c.get_fill_pipeline(uber_key).unwrap_or_else(|| {
                                    let p = match &shader {
                                        Some(s) => fill::FillPass::build_pipeline(device, &cached.layout, s),
                                        None => {
                                            let (s, p) = Self::compile_uber_for_key(device, uber_key, |s| fill::FillPass::build_pipeline(device, &cached.layout, s));
                                            c.set_uber_shader(uber_key, s.clone());
                                            shader = Some(s);
                                            p
                                        }
                                    };
                                    c.put_fill_pipeline(uber_key, p.clone());
                                    p
                                });
                                let fill = fill::FillPass::from_pipeline(device, fill_pipe, fill::FillBindings {
                                    layout: &cached.bind_layout,
                                    globals: cx.globals,
                                    outlines: &outlines,
                                    stand_in: cx.stand_in,
                                    image_sampler: cx.image_sampler,
                                });
                                let event = Event::Built { source: cached.source, outlines, fill };
                                built = Some(Built {
                                    bind_layout: cached.bind_layout,
                                    layout: cached.layout,
                                    shader,
                                    pipeline,
                                    source: cached.source,
                                });
                                event
                            }
                            Err(why) => Event::Refused(why),
                        };
                        queue.extend(state.step(next));
                        continue;
                    }

                    let fill_pass = |layout: &wgpu::PipelineLayout, bind_layout: &wgpu::BindGroupLayout, shader: &dxbc::Shaders| {
                        fill::FillPass::new(device, layout, shader, fill::FillBindings { layout: bind_layout, globals: cx.globals, outlines: &outlines, stand_in: cx.stand_in, image_sampler: cx.image_sampler })
                    };
                    // The fill pass's pipeline is made while the uber pipeline is (`beside`).
                    let made = std::sync::Mutex::new(None);
                    let with = |layout: &wgpu::PipelineLayout, bind_layout: &wgpu::BindGroupLayout, shader: &dxbc::Shaders| {
                        *made.lock().unwrap_or_else(|e| e.into_inner()) = Some(fill_pass(layout, bind_layout, shader));
                    };
                    let next = match Self::build_windfoil(device, cx.format, cx.vertex_entry, &with) {
                        Ok(b) => {
                            let fill = made.into_inner().unwrap_or_else(|e| e.into_inner()).unwrap_or_else(|| {
                                fill_pass(&b.layout, &b.bind_layout, b.shader.as_ref().expect("fresh build carries shader"))
                            });
                            if let Some(c) = &device_cache {
                                c.put_uber(uber_key, cache::CachedUber {
                                    bind_layout: b.bind_layout.clone(),
                                    layout: b.layout.clone(),
                                    shader: b.shader.clone(),
                                    source: b.source,
                                });
                                c.put_uber_pipeline(pipe_key, b.pipeline.clone());
                                c.put_fill_pipeline(uber_key, fill.pipeline().clone());
                            }
                            let event = Event::Built { source: b.source, outlines, fill };
                            built = Some(b);
                            event
                        }
                        Err(why) => Event::Refused(why),
                    };
                    queue.extend(state.step(next));
                }
                Effect::Fallback(why) => eprintln!("rune: glyphs can't draw from outlines here ({why}); text draws from the atlas alone"),
            }
        }
        built
    }
    /// A new renderer's shader machine, asked for Windfoil at once.
    pub(super) fn start_windfoil(device: &wgpu::Device, cx: &BuildContext<'_>) -> (Uber, Option<Built>) {
        let mut state = Uber::Classic;
        let built = Self::run(device, cx, &mut state, Event::OutlinesWanted);
        (state, built)
    }

    /// Steps this renderer's shader machine on `event`, taking any Windfoil pipeline it builds;
    /// whether it took one (the caller then makes its atlas pages ones the GPU can fill).
    pub(super) fn select(&mut self, device: &wgpu::Device, event: Event) -> bool {
        let cx = BuildContext { format: self.format, vertex_entry: self.vertex_entry, globals: &self.globals, stand_in: &self.stand_in, image_sampler: &self.image_sampler };
        if let Some(built) = Self::run(device, &cx, &mut self.uber, event) {
            self.adopt(device, built);
            self.rebind_all(device);
            return true;
        }
        false
    }

    /// Windfoil's layouts, shader and pipeline for `format`, from the shipped bytecode where it
    /// matches, else from WGSL; an error where neither builds. `with` makes what else draws with
    /// that shader and layout (the atlas fill pass's pipeline) while the pipeline is made
    /// ([`beside`]); it runs again for each shader tried.
    pub(super) fn build_windfoil(device: &wgpu::Device, format: wgpu::TextureFormat, vertex_entry: &'static str, with: &With<'_>) -> Result<Built, String> {
        #[cfg(test)]
        if super::shader_check::refuse_windfoil() {
            return Err("windfoil shader refused by test hook".into());
        }
        let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: None, entries: &windfoil_bind_entries() });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&bind_layout)], immediate_size: 0 });
        let make_pipeline = |shader: &dxbc::Shaders| beside(|| with(&layout, &bind_layout, shader), || Self::pipeline(device, &layout, shader, format, vertex_entry, Blend::SourceOver));
        #[cfg(target_os = "windows")]
        if let Some((shader, pipeline)) = dxbc::uber(device, make_pipeline) {
            return Ok(Built { bind_layout, layout, shader: Some(shader), pipeline, source: Source::Precompiled });
        }
        #[cfg(target_os = "macos")]
        if let Some((shader, pipeline)) = windfoil_metallib::load(device, make_pipeline) {
            return Ok(Built { bind_layout, layout, shader: Some(dxbc::Shaders::one(shader)), pipeline, source: Source::Precompiled });
        }
        let (shader, pipeline) = compile(device, windfoil_wgsl(), make_pipeline)?;
        Ok(Built { bind_layout, layout, shader: Some(shader), pipeline, source: Source::Compiled })
    }

    /// Whether this frame's subpixel text can blend by channel, starting the pipeline the first
    /// time it's asked: from the shipped bytecode at once where it matches, else compiled on a
    /// thread, which `frame_wake` tells when it's done. Until then subpixel text draws grayscale.
    /// `want`: this frame's text draws subpixel masks. A compile already running is collected
    /// either way, since text draws grayscale while it runs.
    pub(super) fn lcd_ready(&mut self, device: &wgpu::Device, want: bool) -> bool {
        if want && matches!(self.lcd, Lcd::Unbuilt) && self.uber.outlines().is_some() {
            self.lcd = match self.start_lcd(device) {
                Ok(lcd) => lcd,
                Err(why) => Self::refuse_lcd(&why),
            };
            if matches!(self.lcd, Lcd::Built(_)) { self.lcd_built(); }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Lcd::Building(done) = &self.lcd {
            match done.try_recv() {
                Ok(Ok(pipeline)) => {
                    self.lcd = Lcd::Built(pipeline);
                    self.lcd_built();
                }
                Ok(Err(why)) => self.lcd = Self::refuse_lcd(&why),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.lcd = Self::refuse_lcd("its compile ended without a pipeline"),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        want && matches!(self.lcd, Lcd::Built(_))
    }

    /// Subpixel text can blend by channel from now on: it switches at its next frame, on the CPU
    /// and the GPU together, which the window is asked for.
    fn lcd_built(&self) {
        crate::text::note_dual_source(true);
        if let Some(wake) = &self.frame_wake { wake.notify(); }
    }

    fn refuse_lcd(why: &str) -> Lcd {
        eprintln!("rune: subpixel text can't blend by channel here ({why}); it draws grayscale");
        crate::text::note_dual_source(false);
        Lcd::Refused
    }

    fn start_lcd(&self, device: &wgpu::Device) -> Result<Lcd, String> {
        use super::pipelines::cache;
        if !device.features().contains(wgpu::Features::DUAL_SOURCE_BLENDING) {
            return Err("the device has no dual-source blending".into());
        }
        let precompiled = cache::windfoil_precompiled();
        let lcd_key = cache::LcdPipelineKey {
            uber: self.uber_key,
            format: self.format,
            vertex_entry: self.vertex_entry,
            precompiled,
        };
        let device_cache = cache::for_device(device);
        if let Some(pipeline) = device_cache.as_ref().and_then(|c| c.get_lcd_pipeline(lcd_key)) {
            return Ok(Lcd::Built(pipeline));
        }
        let wgsl = dual_wgsl().ok_or("shader.wgsl's fragment entry moved")?;
        let (layout, format, entry) = (self.layout.clone(), self.format, self.vertex_entry);
        #[cfg(target_os = "windows")]
        if let Some((shaders, pipeline)) = dxbc::uber_dual(device, |shader| lcd_pipeline(device, &layout, format, entry, shader)) {
            if let Some(c) = &device_cache {
                c.put_lcd_shader(true, shaders);
                c.put_lcd_pipeline(lcd_key, pipeline.clone());
            }
            return Ok(Lcd::Built(pipeline));
        }
        #[cfg(target_arch = "wasm32")]
        {
            let res = if let Some(shaders) = device_cache.as_ref().and_then(|c| c.get_lcd_shader(false)) {
                super::shader_check::checked_sync(device, || lcd_pipeline(device, &layout, format, entry, &shaders))
                    .map(|pipeline| (shaders, pipeline))
                    .map_err(String::from)
            } else {
                compile(device, &wgsl, |shader| lcd_pipeline(device, &layout, format, entry, shader))
            };
            return res.map(|(shaders, pipeline)| {
                if let Some(c) = &device_cache {
                    c.put_lcd_shader(false, shaders);
                    c.put_lcd_pipeline(lcd_key, pipeline.clone());
                }
                Lcd::Built(pipeline)
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (sent, done) = std::sync::mpsc::channel();
            let (device, wake) = (device.clone(), self.frame_wake.clone());
            std::thread::Builder::new()
                .name("rune-subpixel-shader".into())
                .spawn(move || {
                    let built = if let Some(shaders) = device_cache.as_ref().and_then(|c| c.get_lcd_shader(false)) {
                        super::shader_check::checked_sync(&device, || lcd_pipeline(&device, &layout, format, entry, &shaders))
                            .map(|pipeline| (shaders, pipeline))
                            .map_err(String::from)
                    } else {
                        compile(&device, &wgsl, |shader| lcd_pipeline(&device, &layout, format, entry, shader))
                    };
                    let pipeline = built.map(|(shaders, pipeline)| {
                        if let Some(c) = &device_cache {
                            c.put_lcd_shader(false, shaders);
                            c.put_lcd_pipeline(lcd_key, pipeline.clone());
                        }
                        pipeline
                    });
                    // A renderer dropped meanwhile has no receiver: nothing to tell.
                    sent.send(pipeline).ok();
                    if let Some(wake) = wake { wake.notify(); }
                })
                .map_err(|e| format!("no thread to compile it on: {e}"))?;
            Ok(Lcd::Building(done))
        }
    }

    /// The window's wake, which a subpixel pipeline compiled off this thread tells when it's
    /// ready, so a window that rests meanwhile still draws its next frame with it.
    pub(crate) fn set_frame_wake(&mut self, wake: &std::sync::Arc<crate::live::Wake>) {
        if !self.frame_wake.as_ref().is_some_and(|w| std::sync::Arc::ptr_eq(w, wake)) {
            self.frame_wake = Some(wake.clone());
        }
    }

    #[cfg(test)]
    pub(crate) fn has_frame_wake(&self) -> bool {
        self.frame_wake.is_some()
    }

    /// The subpixel pipeline compiled from WGSL now, on this thread, for the tools that capture
    /// its HLSL (`regen_dxbc`): it bypasses the shipped bytecode.
    #[doc(hidden)]
    pub fn compile_subpixel_now(&mut self, device: &wgpu::Device) -> Result<(), String> {
        let wgsl = dual_wgsl().ok_or("shader.wgsl's fragment entry moved")?;
        let (layout, format, entry) = (self.layout.clone(), self.format, self.vertex_entry);
        let (_, pipeline) = compile(device, &wgsl, |shader| lcd_pipeline(device, &layout, format, entry, shader))?;
        self.lcd = Lcd::Built(pipeline);
        Ok(())
    }

    /// Compiles the pipeline pinned to `KIND_*` `kind` (`pinned_wgsl`) from WGSL now, so wgpu logs
    /// its HLSL (`regen_dxbc`): it bypasses the shipped bytecode.
    #[doc(hidden)]
    pub fn compile_pinned_now(&mut self, device: &wgpu::Device, kind: u32) -> Result<(), String> {
        let wgsl = pinned_wgsl(kind).ok_or("shader.wgsl's PINNED_KIND moved")?;
        let (layout, format, entry) = (self.layout.clone(), self.format, self.vertex_entry);
        compile(device, &wgsl, |shader| Self::pipeline(device, &layout, shader, format, entry, Blend::SourceOver))?;
        Ok(())
    }

    /// Spawns background compilation of per-kind pinned pipelines (shipped DXBC on Windows;
    /// `wgpu::PipelineCache`-backed WGSL on hardware Vulkan). General shader draws until ready.
    #[allow(unsafe_code)]
    pub(super) fn start_pinned(&mut self, device: &wgpu::Device) {
        self.pinned = None;
        self.pinned_building = None;
        #[cfg(target_os = "windows")]
        if matches!(self.uber, Uber::Windfoil { source: Source::Precompiled, .. }) && self.vertex_entry == "vs" {
            let device_cache = super::pipelines::cache::for_device(device);
            if let Some(cached) = device_cache.as_ref().and_then(|c| c.get_pinned(self.format, true)) {
                self.pinned = Some(cached);
                return;
            }
            let (sent, done) = std::sync::mpsc::channel();
            let (device, layout, format) = (device.clone(), self.layout.clone(), self.format);
            let spawned = std::thread::Builder::new()
                .name("rune-pinned-pipelines".into())
                // A renderer dropped meanwhile has no receiver: nothing to tell.
                .spawn(move || {
                    // Below normal, as the CPU frame's helpers are: on a two-core machine a cold driver cache makes this a
                    // 150 ms compile, which mustn't compete with the first input.
                    // SAFETY: this thread's pseudo-handle.
                    unsafe { windows_sys::Win32::System::Threading::SetThreadPriority(windows_sys::Win32::System::Threading::GetCurrentThread(), windows_sys::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL) };
                    let pinned = make_pinned(&device, &layout, format);
                    if !pinned.is_empty() && let Some(c) = &device_cache {
                        c.put_pinned(format, true, pinned.clone());
                    }
                    sent.send(pinned).ok();
                });
            if spawned.is_ok() {
                self.pinned_building = Some((format, done));
                return;
            }
        }
        #[cfg(any(target_os = "android", target_os = "linux"))]
        if matches!(self.uber, Uber::Windfoil { .. }) && self.vertex_entry == "vs"
            && should_build_vulkan_pinned(device.adapter_info().backend, device.adapter_info().device_type)
        {
            let device_cache = super::pipelines::cache::for_device(device);
            if let Some(cached) = device_cache.as_ref().and_then(|c| c.get_pinned(self.format, false)) {
                self.pinned = Some(cached);
                return;
            }
            let (sent, done) = std::sync::mpsc::channel();
            let (device, layout, format) = (device.clone(), self.layout.clone(), self.format);
            if std::thread::Builder::new().name("rune-pinned-pipelines".into()).spawn(move || {
                let pinned = make_pinned_vulkan(&device, &layout, format);
                if !pinned.is_empty() && let Some(c) = &device_cache { c.put_pinned(format, false, pinned.clone()); }
                super::pipelines::cache::flush_pipeline_cache_async(&device);
                sent.send(pinned).ok();
            }).is_ok() {
                self.pinned_building = Some((format, done));
                return;
            }
        }
        let _ = device;
        self.pinned = Some(Vec::new());
    }

    /// Takes the pinned pipelines once their thread has made them for this format (one made for a format the
    /// renderer has since left is dropped, and that format's next use starts again).
    pub(super) fn take_pinned(&mut self) {
        let Some((format, done)) = &self.pinned_building else { return };
        // Frame-profile builds with `RUNE_PINNED=all` wait for them, so a capture's every frame draws pinned (the
        // screen comparison forces the split on); every other build never waits.
        #[cfg(feature = "frame-profile")]
        let got = if super::pinned_forced() == Some(true) { done.recv().map_err(|_| std::sync::mpsc::TryRecvError::Disconnected) } else { done.try_recv() };
        #[cfg(not(feature = "frame-profile"))]
        let got = done.try_recv();
        match got {
            Ok(pinned) => {
                if *format == self.format { self.pinned = Some(pinned); }
                self.pinned_building = None;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.pinned = Some(Vec::new());
                self.pinned_building = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }
    /// Waits for the pinned pipelines a thread is making (`start_pinned`): a process that only
    /// warms the driver's cache has no later frame to take them in.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub(crate) fn wait_pinned(&mut self) {
        let Some((format, done)) = self.pinned_building.take() else { return };
        let pinned = done.recv().unwrap_or_default();
        if format == self.format { self.pinned = Some(pinned); }
    }
    /// Takes `built` as the renderer's shader: every pipeline again from it. Bind groups follow
    /// once the outline texture exists (`rebind_all`).
    fn adopt(&mut self, device: &wgpu::Device, built: Built) {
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
        self.layers.blend_pipelines.clear();
        self.layers.affine = None;
        self.backdrop_blur = None;
        self.lcd = Lcd::Unbuilt;
        // The pinned pipelines again from the new shader, on their thread: the general shader draws until they're in.
        self.pinned_extra.clear();
        self.start_pinned(device);
    }
}

/// The subpixel pipeline from `shader`'s stages: Windfoil's, blending each channel by the
/// fragment's second output.
fn lcd_pipeline(device: &wgpu::Device, layout: &wgpu::PipelineLayout, format: wgpu::TextureFormat, vertex_entry: &'static str, shader: &dxbc::Shaders) -> wgpu::RenderPipeline {
    let blend = wgpu::BlendState {
        color: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::OneMinusSrc1, operation: wgpu::BlendOperation::Add },
        alpha: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add },
    };
    Renderer::pipeline_with(device, layout, shader, format, vertex_entry, "uber subpixel", blend)
}

/// `wgsl`'s module and pipeline, compiled now, or the error the device reported.
fn compile(device: &wgpu::Device, wgsl: &str, make_pipeline: impl FnOnce(&dxbc::Shaders) -> wgpu::RenderPipeline) -> Result<(dxbc::Shaders, wgpu::RenderPipeline), String> {
    super::shader_check::checked_sync(device, || {
        let shader = dxbc::Shaders::one(device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("uber"), source: wgpu::ShaderSource::Wgsl(wgsl.into()) }));
        let pipeline = make_pipeline(&shader);
        (shader, pipeline)
    })
    .map_err(Into::into)
}

/// The pinned pipelines for `format` (`Renderer::start_pinned`'s thread): none taken (refused, or every fragment
/// stale) is none at all, so nothing is split.
#[cfg(target_os = "windows")]
fn make_pinned(device: &wgpu::Device, layout: &wgpu::PipelineLayout, format: wgpu::TextureFormat) -> Vec<Option<wgpu::RenderPipeline>> {
    #[cfg(feature = "frame-profile")]
    let started = crate::time::now();
    let pinned: Vec<_> = PINNED.iter().map(|&kind| dxbc::uber_pinned(device, kind, |shader| Renderer::pipeline(device, layout, shader, format, "vs", Blend::SourceOver)).map(|(_, p)| p)).collect();
    // Frame-profile builds: what making them costs, and what the run-time freshness check before `PINNED_FRESH`
    // cost (three `pinned_wgsl` and their hashes).
    #[cfg(feature = "frame-profile")]
    {
        let made = started.elapsed();
        let checked = crate::time::now();
        let old: usize = PINNED.iter().filter_map(|&kind| super::pinned_wgsl_blake3(kind)).map(|h| h.len()).sum();
        eprintln!("rune-warm pinned pipelines: {:.0} us to make {} of 3 on their thread (the run-time check they replace: {:.0} us, {old} hex)", made.as_secs_f64() * 1e6, pinned.iter().filter(|p| p.is_some()).count(), checked.elapsed().as_secs_f64() * 1e6);
    }
    if pinned.iter().any(Option::is_some) { pinned } else { Vec::new() }
}

/// Builds Vulkan pinned pipelines (`Rect`, `Shadow`, Windfoil `Glyph`, `Image`, `image_fast`,
/// outline-free `GlyphAtlas`, outline-free `Layer`) on a background thread using `wgpu::PipelineCache`.
#[cfg(any(target_os = "android", target_os = "linux"))]
fn make_pinned_vulkan(device: &wgpu::Device, layout: &wgpu::PipelineLayout, format: wgpu::TextureFormat) -> Vec<Option<wgpu::RenderPipeline>> {
    let slot = |wgsl: &str, label: &str| compile(device, wgsl, |s| Renderer::pipeline_with(device, layout, s, format, "vs", label, super::blend_state(Blend::SourceOver))).ok().map(|(_, p)| p);
    let pinned = vec![
        pinned_classic_wgsl(Kind::Rect.as_u32()).and_then(|w| slot(&w, "uber pinned rect")),
        pinned_classic_wgsl(Kind::Shadow.as_u32()).and_then(|w| slot(&w, "uber pinned shadow")),
        pinned_wgsl(Kind::Glyph.as_u32()).and_then(|w| slot(&w, "uber pinned glyph")),
        pinned_classic_wgsl(Kind::Image.as_u32()).and_then(|w| slot(&w, "uber pinned image")),
        slot(image_fast_wgsl(), "uber pinned image fast"),
        pinned_classic_wgsl(Kind::Glyph.as_u32()).and_then(|w| slot(&w, "uber pinned glyph atlas")),
        pinned_classic_wgsl(Kind::Layer.as_u32()).and_then(|w| slot(&w, "uber pinned layer")),
    ];
    if pinned.iter().any(Option::is_some) { pinned } else { Vec::new() }
}