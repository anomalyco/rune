//! Windfoil's subpixel (dual-source) pipelines for the window ([`Lcd`]): started the first frame
//! text draws subpixel masks, taken immediately from `DevicePipelineCache` on a hit, else built
//! on a background thread (including shipped DXBC PSO creation on Windows) while subpixel text
//! draws grayscale.
//!
//! Builds both the full dual-source uber pipeline (for outline RGB/BGR glyphs and unsplit mixed
//! spans) and the outline-free `glyph_lcd_atlas` pipeline (for ClearType / Windfoil `lcd_mask`
//! atlas runs with zero `outline.wgsl` curve loops or non-glyph kinds).

#[cfg(not(target_arch = "wasm32"))]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::JoinHandle;

use super::*;

/// Owned state of an in-flight native `rune-subpixel-shader` worker thread.
///
/// UI-thread transitions retire `thread` into `Renderer::lcd_draining` via [`Self::retire`] so
/// the UI thread never blocks; dropping directly (e.g. `Renderer::drop`) cancels and joins
/// `thread` ahead of GPU handles.
#[cfg(not(target_arch = "wasm32"))]
struct LcdBuildOutput {
    lcd_key: crate::pipelines::cache::LcdPipelineKey,
    shaders: Option<dxbc::Shaders>,
    atlas_shaders: Option<dxbc::Shaders>,
    uber: rune_gpu::RenderPipeline,
    atlas: Option<rune_gpu::RenderPipeline>,
}

#[cfg(not(target_arch = "wasm32"))]
pub struct LcdBuilding {
    cancel: Arc<AtomicBool>,
    done: mpsc::Receiver<Result<LcdBuildOutput, String>>,
    thread: Option<JoinHandle<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl LcdBuilding {
    fn retire(&mut self) -> Option<JoinHandle<()>> {
        self.cancel.store(true, Ordering::Release);
        self.thread.take()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for LcdBuilding {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct LcdBuildJob {
    device: rune_gpu::Device,
    layout: rune_gpu::PipelineLayout,
    format: rune_gpu::TextureFormat,
    entry: &'static str,
    cached_wgsl_shaders: Option<dxbc::Shaders>,
    cached_atlas_shaders: Option<dxbc::Shaders>,
    lcd_key: crate::pipelines::cache::LcdPipelineKey,
    #[cfg(target_os = "windows")]
    use_dxbc: bool,
    cancel: Arc<AtomicBool>,
    sent: mpsc::Sender<Result<LcdBuildOutput, String>>,
    wake: Option<Arc<rune_core::live::Wake>>,
}

#[cfg(not(target_arch = "wasm32"))]
fn build_lcd_atlas_native(job: &LcdBuildJob) -> (Option<dxbc::Shaders>, Option<rune_gpu::RenderPipeline>) {
    if job.entry != "vs" || job.cancel.load(Ordering::Acquire) {
        return (None, None);
    }
    #[cfg(target_os = "windows")]
    if job.use_dxbc
        && let Some((_shaders, pipeline)) =
            dxbc::glyph_lcd_atlas(&job.device, crate::uber_wgsl::glyph_lcd_atlas(), |shader| {
                lcd_atlas_pipeline(&job.device, &job.layout, job.format, shader)
            })
    {
        return (None, Some(pipeline));
    }
    if job.cancel.load(Ordering::Acquire) {
        return (None, None);
    }
    if let Some(shaders) = &job.cached_atlas_shaders
        && let Ok(pipeline) = crate::shader_check::checked_sync(&job.device, || {
            lcd_atlas_pipeline(&job.device, &job.layout, job.format, shaders)
        })
    {
        return (Some(shaders.clone()), Some(pipeline));
    }
    match compile(&job.device, crate::uber_wgsl::glyph_lcd_atlas(), |shader| {
        lcd_atlas_pipeline(&job.device, &job.layout, job.format, shader)
    }) {
        Ok((shaders, pipeline)) => (Some(shaders), Some(pipeline)),
        Err(_) => (None, None),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run_lcd_worker(job: LcdBuildJob) {
    if job.cancel.load(Ordering::Acquire) {
        return;
    }
    #[cfg(target_os = "windows")]
    let dxbc_uber = if job.use_dxbc {
        dxbc::uber_dual(&job.device, |shader| {
            lcd_pipeline(&job.device, &job.layout, job.format, job.entry, shader)
        })
        .map(|(_shaders, pipeline)| pipeline)
    } else {
        None
    };
    #[cfg(not(target_os = "windows"))]
    let dxbc_uber: Option<rune_gpu::RenderPipeline> = None;

    let uber_built: Result<(Option<dxbc::Shaders>, rune_gpu::RenderPipeline), String> =
        if let Some(pipeline) = dxbc_uber {
            Ok((None, pipeline))
        } else if job.cancel.load(Ordering::Acquire) {
            return;
        } else if let Some(shaders) = &job.cached_wgsl_shaders {
            crate::shader_check::checked_sync(&job.device, || {
                lcd_pipeline(&job.device, &job.layout, job.format, job.entry, shaders)
            })
            .map(|pipeline| (Some(shaders.clone()), pipeline))
            .map_err(String::from)
        } else {
            match dual_wgsl() {
                Some(wgsl) => compile(&job.device, &wgsl, |shader| {
                    lcd_pipeline(&job.device, &job.layout, job.format, job.entry, shader)
                })
                .map(|(shaders, pipeline)| (Some(shaders), pipeline)),
                None => Err("shader.wgsl's fragment entry moved".into()),
            }
        };
    if job.cancel.load(Ordering::Acquire) {
        return;
    }
    let result = uber_built.map(|(shaders, uber)| {
        let (atlas_shaders, atlas) = build_lcd_atlas_native(&job);
        LcdBuildOutput {
            lcd_key: job.lcd_key,
            shaders,
            atlas_shaders,
            uber,
            atlas,
        }
    });
    if job.cancel.load(Ordering::Acquire) {
        return;
    }
    // Only notify wake if a live receiver took the result; dropped/cancelled receivers never wake.
    if job.sent.send(result).is_ok()
        && let Some(wake) = job.wake
    {
        wake.notify();
    }
}

/// Whether a Windows renderer should avoid monolithic Windfoil uber shaders (`uber.fs` and
/// `uber.fs-dual`, both precompiled DXBC and runtime-compiled WGSL) when active spatial nodes are
/// present.
///
/// On Windows D3D12 WARP (`Microsoft Basic Render Driver`, `Dx12` + `Cpu`), monolithic Windfoil
/// shaders can silently drop or corrupt spatially tagged (`spatial_id != 0`) geometry. Non-Windows
/// targets, hardware GPUs (or renderers with `is_software_adapter == false`), and non-WARP
/// software backends return `false`.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
#[inline]
pub(crate) const fn should_avoid_warp_dual_uber_for_spatial(
    is_windows: bool,
    is_software_adapter: bool,
    is_dx12_warp: bool,
) -> bool {
    is_windows && is_software_adapter && is_dx12_warp
}

/// Windfoil's subpixel pipelines for the window, built the first frame text draws subpixel masks
/// (`FontSmoothing::WindfoilRgb`, `ClearType`) on a Windfoil renderer whose device blends by a
/// second output. Layers keep the plain pipeline, so text in them draws grayscale.
pub enum Lcd {
    Unbuilt,
    /// Pipeline creation (shipped DXBC PSO or WGSL compilation) runs on a background thread so
    /// the UI thread never stalls inside `FrameStage::GlyphAtlas`; subpixel text draws grayscale
    /// meanwhile and switches as soon as `frame_wake` triggers the next frame.
    #[cfg(not(target_arch = "wasm32"))]
    Building(Box<LcdBuilding>),
    Built {
        /// Full dual-source uber pipeline (handles outline RGB/BGR glyphs and unsplit mixed spans).
        uber: rune_gpu::RenderPipeline,
        /// Specialized outline-free dual-source LCD atlas pipeline (`glyph_lcd_atlas.wgsl`).
        atlas: Option<rune_gpu::RenderPipeline>,
        /// Avoid binding monolithic Windfoil dual-source uber on passes with active spatial nodes
        /// (all Windows D3D12 WARP adapters, precompiled DXBC and runtime WGSL alike).
        warp_avoid_spatial_uber: bool,
    },
    /// It can't be built here: subpixel text draws grayscale from now on.
    Refused,
}

impl Lcd {
    #[inline]
    pub fn uber(&self) -> Option<&rune_gpu::RenderPipeline> {
        match self {
            Self::Built { uber, .. } => Some(uber),
            _ => None,
        }
    }

    #[inline]
    pub fn atlas(&self) -> Option<&rune_gpu::RenderPipeline> {
        match self {
            Self::Built { atlas, .. } => atlas.as_ref(),
            _ => None,
        }
    }

    #[inline]
    pub(crate) const fn warp_avoid_spatial_uber(&self) -> bool {
        matches!(self, Self::Built { warp_avoid_spatial_uber: true, .. })
    }

    #[inline]
    pub(crate) const fn is_building(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            matches!(self, Self::Building(_))
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }
}

impl Renderer {
    /// Replaces `self.lcd` with `next`, retiring any in-flight native `Lcd::Building` worker into
    /// `self.lcd_draining` without blocking the UI thread.
    fn replace_lcd(&mut self, next: Lcd) {
        let prev = std::mem::replace(&mut self.lcd, next);
        #[cfg(not(target_arch = "wasm32"))]
        if let Lcd::Building(mut job) = prev
            && let Some(thread) = job.retire()
        {
            self.lcd_draining.push_and_reap(thread);
        }
        #[cfg(target_arch = "wasm32")]
        drop(prev);
    }

    /// Resets `self.lcd` to `Lcd::Unbuilt` (format switch / shader swap), retiring any active
    /// background worker non-blockingly.
    pub(crate) fn reset_lcd(&mut self) {
        self.replace_lcd(Lcd::Unbuilt);
    }

    /// Cancels and retires an in-flight `Lcd::Building` worker (for hidden rest / park) without
    /// discarding an already-built `Lcd::Built` pipeline or blocking the UI thread.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fn cancel_lcd_build(&mut self) {
        if matches!(self.lcd, Lcd::Building(_)) {
            self.replace_lcd(Lcd::Unbuilt);
        }
    }

    /// Non-blockingly reaps any finished `rune-subpixel-shader` worker threads.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fn reap_lcd_workers(&mut self) {
        self.lcd_draining.reap_finished();
    }

    /// Whether this frame's subpixel text can blend by channel, starting the pipeline the first
    /// time it's asked: taken from `DevicePipelineCache` in O(1) when already cached, else built on
    /// a background thread (even when DXBC matches on Windows) which notifies `frame_wake` when
    /// ready. Until then subpixel text draws grayscale. `want`: this frame's text draws subpixel
    /// masks. A compile already running is collected either way, since text draws grayscale while
    /// it runs.
    pub fn lcd_ready(&mut self, device: &rune_gpu::Device, want: bool) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        self.lcd_draining.reap_finished();
        if want && matches!(self.lcd, Lcd::Unbuilt) && self.uber.outlines().is_some() {
            #[cfg(not(target_arch = "wasm32"))]
            if self.is_host_lost_or_terminal_failed() {
                return false;
            }
            let next = match self.start_lcd(device) {
                Ok(lcd) => lcd,
                Err(why) => Self::refuse_lcd(&why),
            };
            self.replace_lcd(next);
            if matches!(self.lcd, Lcd::Built { .. }) {
                self.lcd_built();
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        let polled = if let Lcd::Building(job) = &self.lcd {
            match job.done.try_recv() {
                Ok(Ok(out)) => Some(Ok(out)),
                Ok(Err(why)) => Some(Err(why)),
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("its compile ended without a pipeline".into()))
                }
                Err(mpsc::TryRecvError::Empty) => None,
            }
        } else {
            None
        };
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(res) = polled {
            match res {
                Ok(out) => {
                    if let Some(c) = crate::pipelines::cache::for_device(device) {
                        if let Some(shaders) = out.shaders {
                            c.put_lcd_shader(false, shaders);
                        }
                        if let Some(atlas_shaders) = out.atlas_shaders {
                            c.put_lcd_atlas_shader(false, atlas_shaders);
                        }
                        c.put_lcd_pipeline(
                            out.lcd_key,
                            crate::pipelines::cache::CachedLcdPipelines {
                                uber: out.uber.clone(),
                                atlas: out.atlas.clone(),
                            },
                        );
                    }
                    crate::pipelines::cache::flush_pipeline_cache_async(device);
                    self.replace_lcd(Lcd::Built {
                        uber: out.uber,
                        atlas: out.atlas,
                        warp_avoid_spatial_uber: self.warp_avoid_spatial_uber_for(device),
                    });
                    self.lcd_built();
                }
                Err(why) => self.replace_lcd(Self::refuse_lcd(&why)),
            }
        }
        want && matches!(self.lcd, Lcd::Built { .. })
    }

    /// Subpixel text can blend by channel from now on: it switches at its next frame, on the CPU
    /// and the GPU together, which the window is asked for.
    fn lcd_built(&self) {
        rune_paint::atlas::note_dual_source(true);
        if let Some(wake) = &self.frame_wake {
            wake.notify();
        }
    }

    fn emit_lcd_refused(why: &str) {
        let msg = format!("subpixel text can't blend by channel here ({why}); it draws grayscale");
        eprintln!("rune: {msg}");
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Shader,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::ShaderTextFallback,
            None,
            &msg,
        );
    }

    fn refuse_lcd(why: &str) -> Lcd {
        Self::emit_lcd_refused(why);
        rune_paint::atlas::note_dual_source(false);
        Lcd::Refused
    }

    fn start_lcd(&self, device: &rune_gpu::Device) -> Result<Lcd, String> {
        use crate::pipelines::cache;
        if !device.features().contains(rune_gpu::Features::DUAL_SOURCE_BLENDING) {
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
        if let Some(cached) = device_cache.as_ref().and_then(|c| c.get_lcd_pipeline(lcd_key)) {
            return Ok(Lcd::Built {
                uber: cached.uber,
                atlas: cached.atlas,
                warp_avoid_spatial_uber: self.warp_avoid_spatial_uber_for(device),
            });
        }
        let (layout, format, entry) = (self.layout.clone(), self.format, self.vertex_entry);
        #[cfg(target_arch = "wasm32")]
        {
            let wgsl = dual_wgsl().ok_or("shader.wgsl's fragment entry moved")?;
            let res = if let Some(shaders) =
                device_cache.as_ref().and_then(|c| c.get_lcd_shader(false))
            {
                crate::shader_check::checked_sync(device, || {
                    lcd_pipeline(device, &layout, format, entry, &shaders)
                })
                .map(|pipeline| (shaders, pipeline))
                .map_err(String::from)
            } else {
                compile(device, &wgsl, |shader| {
                    lcd_pipeline(device, &layout, format, entry, shader)
                })
            };
            res.map(|(shaders, uber)| {
                let (atlas_shaders, atlas) = if entry == "vs" {
                    if let Some(a_sh) =
                        device_cache.as_ref().and_then(|c| c.get_lcd_atlas_shader(false))
                    {
                        match crate::shader_check::checked_sync(device, || {
                            lcd_atlas_pipeline(device, &layout, format, &a_sh)
                        }) {
                            Ok(p) => (Some(a_sh), Some(p)),
                            Err(_) => (None, None),
                        }
                    } else {
                        match compile(device, crate::uber_wgsl::glyph_lcd_atlas(), |shader| {
                            lcd_atlas_pipeline(device, &layout, format, shader)
                        }) {
                            Ok((a_sh, p)) => (Some(a_sh), Some(p)),
                            Err(_) => (None, None),
                        }
                    }
                } else {
                    (None, None)
                };
                if let Some(c) = &device_cache {
                    c.put_lcd_shader(false, shaders);
                    if let Some(a_sh) = atlas_shaders {
                        c.put_lcd_atlas_shader(false, a_sh);
                    }
                    c.put_lcd_pipeline(
                        lcd_key,
                        cache::CachedLcdPipelines {
                            uber: uber.clone(),
                            atlas: atlas.clone(),
                        },
                    );
                }
                Lcd::Built { uber, atlas, warp_avoid_spatial_uber: false }
            })
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (sent, done) = mpsc::channel();
            let cancel = Arc::new(AtomicBool::new(false));
            #[cfg(target_os = "windows")]
            let use_dxbc = dxbc::enabled();
            let cached_wgsl_shaders = device_cache.as_ref().and_then(|c| c.get_lcd_shader(false));
            let cached_atlas_shaders =
                device_cache.as_ref().and_then(|c| c.get_lcd_atlas_shader(false));
            let job = LcdBuildJob {
                device: device.clone(),
                layout,
                format,
                entry,
                cached_wgsl_shaders,
                cached_atlas_shaders,
                lcd_key,
                #[cfg(target_os = "windows")]
                use_dxbc,
                cancel: Arc::clone(&cancel),
                sent,
                wake: self.frame_wake.clone(),
            };
            let thread = std::thread::Builder::new()
                .name("rune-subpixel-shader".into())
                .spawn(move || {
                    #[cfg(target_vendor = "apple")]
                    rune_objc::autoreleasepool(|| run_lcd_worker(job));
                    #[cfg(not(target_vendor = "apple"))]
                    run_lcd_worker(job);
                })
                .map_err(|e| format!("no thread to compile it on: {e}"))?;
            Ok(Lcd::Building(Box::new(LcdBuilding {
                cancel,
                done,
                thread: Some(thread),
            })))
        }
    }

    /// The window's wake, which a subpixel pipeline compiled off this thread tells when it's
    /// ready, so a window that rests meanwhile still draws its next frame with it.
    pub fn set_frame_wake(&mut self, wake: &std::sync::Arc<rune_core::live::Wake>) {
        if !self.frame_wake.as_ref().is_some_and(|w| std::sync::Arc::ptr_eq(w, wake)) {
            self.frame_wake = Some(wake.clone());
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_frame_wake(&self) -> bool {
        self.frame_wake.is_some()
    }

    /// Test-only: waits for any in-flight native `rune-subpixel-shader` worker to exit so the
    /// next `prepare` deterministically promotes `Lcd::Building -> Lcd::Built`.
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn wait_lcd(&mut self) {
        if let Lcd::Building(job) = &mut self.lcd
            && let Some(thread) = job.thread.take()
        {
            thread.join().ok();
        }
    }

    /// The subpixel pipeline compiled from WGSL now, on this thread, for the tools that capture
    /// its HLSL (`regen_dxbc`): it bypasses the shipped bytecode.
    #[doc(hidden)]
    pub fn compile_subpixel_now(&mut self, device: &rune_gpu::Device) -> Result<(), String> {
        let wgsl = dual_wgsl().ok_or("shader.wgsl's fragment entry moved")?;
        let (layout, format, entry) = (self.layout.clone(), self.format, self.vertex_entry);
        let (_, uber) = compile(device, &wgsl, |shader| {
            lcd_pipeline(device, &layout, format, entry, shader)
        })?;
        let warp_avoid_spatial_uber = self.warp_avoid_spatial_uber_for(device);
        self.replace_lcd(Lcd::Built { uber, atlas: None, warp_avoid_spatial_uber });
        Ok(())
    }

    #[inline]
    fn warp_avoid_spatial_uber_for(&self, device: &rune_gpu::Device) -> bool {
        #[cfg(target_os = "windows")]
        {
            should_avoid_warp_dual_uber_for_spatial(
                true,
                self.is_software_adapter,
                rune_gpu::present_policy::is_dx12_warp(&device.adapter_info()),
            )
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = device;
            false
        }
    }

    /// Whether this renderer must avoid monolithic Windfoil uber shaders (`uber.fs` and
    /// `uber.fs-dual`) whenever active spatial nodes are present.
    #[inline]
    pub(crate) fn avoid_warp_uber_for_spatial(&self) -> bool {
        #[cfg(target_os = "windows")]
        {
            (self.pinned_building.is_dx12_warp
                && self.is_software_adapter
                && self.uber.outlines().is_some())
                || self.lcd.warp_avoid_spatial_uber()
        }
        #[cfg(not(target_os = "windows"))]
        {
            false
        }
    }

    /// Returns the cached outline-free Classic fallback pipeline for `format` on Windows DX12 WARP.
    #[inline]
    pub(crate) fn warp_classic_general_for(
        &self,
        format: rune_gpu::TextureFormat,
    ) -> Option<&rune_gpu::RenderPipeline> {
        #[cfg(target_os = "windows")]
        {
            self.pinned_building
                .warp_classic_general
                .as_ref()
                .filter(|(f, _)| *f == format)
                .and_then(|(_, p)| p.as_ref())
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = format;
            None
        }
    }

    /// On Windows DX12 WARP with active spatial nodes, ensures pinned pipelines are ready before
    /// drawing (and lazily builds the outline-free Classic fallback when draw-pinned pipelines are
    /// absent, e.g. `RUNE_DISABLE_DXBC=1`, or the frame contains `Other`/`Unknown` kinds).
    #[cfg(target_os = "windows")]
    pub(crate) fn ensure_warp_spatial_pipelines(&mut self, device: &rune_gpu::Device) {
        if !self.avoid_warp_uber_for_spatial() || !self.uploads.has_active_spatial_nodes() {
            return;
        }
        if self.pinned.is_none() && !self.pinned_building.is_building() {
            self.start_pinned(device);
        }
        if self.pinned_building.is_building() {
            self.wait_pinned();
        }
        if self.pinned_building.warp_classic_checked(self.format) {
            return;
        }
        let has_draw_pinned = self
            .pinned
            .as_deref()
            .is_some_and(|p| crate::draw::has_draw_pinned(crate::draw::pinned_mask(p)));
        if has_draw_pinned && !self.active_frame_has_general_only_kind() {
            return;
        }
        let classic = crate::uber_wgsl::classic();
        let built = if !classic.is_empty() && !classic.starts_with("b3:") {
            compile(device, classic, |shader| {
                Renderer::pipeline(
                    device,
                    &self.layout,
                    shader,
                    self.format,
                    self.vertex_entry,
                    Blend::SourceOver,
                )
            })
            .ok()
            .map(|(_, p)| p)
        } else {
            None
        };
        self.pinned_building.warp_classic_general = Some((self.format, built));
    }

    #[cfg(target_os = "windows")]
    fn active_frame_has_general_only_kind(&self) -> bool {
        use crate::draw::RunKind;
        let has_other = |ks: &[RunKind]| ks.iter().any(|k| matches!(k, RunKind::Other | RunKind::Unknown));
        #[cfg(any(feature = "uber-shaders", test))]
        if let Some(arena) = self.uploads.chunks.as_deref()
            && arena.is_active()
        {
            return arena
                .active_chunks
                .iter()
                .any(|ac| arena.slots.get(&ac.chunk_id).is_some_and(|s| has_other(&s.kinds)));
        }
        has_other(&self.kinds)
    }
}

/// Dual-source `SRC1_COLOR` blend state shared by subpixel uber, pinned LCD atlas, and compact
/// LCD glyph pipelines.
pub(crate) const fn lcd_blend_state() -> rune_gpu::BlendState {
    rune_gpu::BlendState {
        color: rune_gpu::BlendComponent {
            src_factor: rune_gpu::BlendFactor::One,
            dst_factor: rune_gpu::BlendFactor::OneMinusSrc1,
            operation: rune_gpu::BlendOperation::Add,
        },
        alpha: rune_gpu::BlendComponent {
            src_factor: rune_gpu::BlendFactor::One,
            dst_factor: rune_gpu::BlendFactor::OneMinusSrcAlpha,
            operation: rune_gpu::BlendOperation::Add,
        },
    }
}

/// The subpixel pipeline from `shader`'s stages: Windfoil's, blending each channel by the
/// fragment's second output.
fn lcd_pipeline(
    device: &rune_gpu::Device,
    layout: &rune_gpu::PipelineLayout,
    format: rune_gpu::TextureFormat,
    vertex_entry: &'static str,
    shader: &dxbc::Shaders,
) -> rune_gpu::RenderPipeline {
    Renderer::pipeline_with(
        device,
        layout,
        shader,
        format,
        vertex_entry,
        "uber subpixel",
        lcd_blend_state(),
    )
}

/// Outline-free dual-source LCD atlas glyph pipeline (`shaders/glyph_lcd_atlas.wgsl`), sharing
/// the uber pipeline layout and `128 B` `Instance` vertex buffer layout.
fn lcd_atlas_pipeline(
    device: &rune_gpu::Device,
    layout: &rune_gpu::PipelineLayout,
    format: rune_gpu::TextureFormat,
    shader: &dxbc::Shaders,
) -> rune_gpu::RenderPipeline {
    let pipeline_cache = crate::pipelines::cache::borrow_pipeline_cache(device);
    let pipeline = shader.create_render_pipeline(
        device,
        &dxbc::RenderPipelineSpec {
            label: Some("glyph lcd atlas"),
            layout: Some(layout),
            vertex_entry: Some("vs_glyph_lcd_atlas"),
            vertex_buffers: &[Some(metallib::uber_vertex_layout())],
            primitive: metallib::uber_primitive(),
            fragment_entry: Some("fs_glyph_lcd_atlas"),
            fragment_constants: &[],
            targets: &[Some(rune_gpu::ColorTargetState {
                format,
                blend: Some(lcd_blend_state()),
                write_mask: rune_gpu::ColorWrites::ALL,
            })],
            cache: pipeline_cache.as_deref(),
        },
    );
    crate::pipelines::cache::note_pipeline_compiled(device);
    pipeline
}

/// Compiles `glyph_lcd_atlas.wgsl` directly from WGSL against `layout`, bypassing precompiled
/// DXBC and `DevicePipelineCache`, so `regen_dxbc` and `pass_dxbc_is_fresh` capture wgpu's HLSL.
pub(crate) fn compile_lcd_atlas_wgsl_now(
    device: &rune_gpu::Device,
    layout: &rune_gpu::PipelineLayout,
    format: rune_gpu::TextureFormat,
) -> Option<rune_gpu::RenderPipeline> {
    if !device.features().contains(rune_gpu::Features::DUAL_SOURCE_BLENDING) {
        return None;
    }
    compile(device, crate::uber_wgsl::glyph_lcd_atlas(), |shader| {
        lcd_atlas_pipeline(device, layout, format, shader)
    })
    .ok()
    .map(|(_, p)| p)
}

#[cfg(test)]
mod diagnostic_tests {
    use std::sync::{Arc, Mutex};
    use rune_core::diagnostic::{
        DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, tap_diagnostics,
    };
    use super::{Lcd, Renderer, should_avoid_warp_dual_uber_for_spatial};

    #[test]
    fn should_avoid_warp_dual_uber_for_spatial_truth_table() {
        for is_windows in [false, true] {
            for is_software in [false, true] {
                for is_warp in [false, true] {
                    assert_eq!(
                        should_avoid_warp_dual_uber_for_spatial(is_windows, is_software, is_warp),
                        is_windows && is_software && is_warp,
                        "({is_windows}, {is_software}, {is_warp})",
                    );
                }
            }
        }
    }

    #[test]
    fn lcd_is_building_and_async_pipelines_pending() {
        assert!(!Lcd::Unbuilt.is_building());
        assert!(!Lcd::Unbuilt.warp_avoid_spatial_uber());
        assert!(!Lcd::Refused.is_building());
        assert!(!Lcd::Refused.warp_avoid_spatial_uber());

        #[cfg(not(target_arch = "wasm32"))]
        {
            use std::sync::{atomic::AtomicBool, mpsc};
            use super::LcdBuilding;

            let (_tx, rx) = mpsc::channel();
            let building = Lcd::Building(Box::new(LcdBuilding {
                cancel: Arc::new(AtomicBool::new(false)),
                done: rx,
                thread: None,
            }));
            assert!(building.is_building());
            assert!(!building.warp_avoid_spatial_uber());

            #[cfg_attr(not(feature = "test-gpu-noop"), allow(unused_mut))]
            let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
            #[cfg(feature = "test-gpu-noop")]
            {
                desc.backends = rune_gpu::Backends::NOOP;
                desc.backend_options.noop.enable = true;
            }
            let instance = rune_gpu::Instance::new(desc);
            if let Ok(adapter) = rune_core::task::block_on(
                instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
            ) && let Ok((device, _queue)) = rune_core::task::block_on(
                adapter.request_device(&rune_gpu::DeviceDescriptor::default()),
            ) && let Ok(mut renderer) =
                Renderer::try_create(&device, rune_gpu::TextureFormat::Bgra8Unorm, false)
            {
                assert!(!renderer.async_pipelines_pending());
                renderer.lcd = building;
                assert!(renderer.async_pipelines_pending());
                renderer.cancel_lcd_build();
                assert!(!renderer.async_pipelines_pending());
            }
        }
    }

    #[test]
    fn refuse_lcd_emits_shader_text_fallback_diagnostic() {
        let tid = std::thread::current().id();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let _guard = tap_diagnostics(move |diag| {
            if std::thread::current().id() == tid {
                rune_core::sync::lock_unpoisoned(&sink).push(diag.clone());
            }
        });

        Renderer::emit_lcd_refused("no dual-source blending");

        let list = rune_core::sync::lock_unpoisoned(&seen);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].subsystem(), DiagnosticSubsystem::Shader);
        assert_eq!(list[0].severity(), DiagnosticSeverity::Degraded);
        assert_eq!(list[0].code(), DiagnosticCode::ShaderTextFallback);
        assert_eq!(list[0].window(), None);
        assert!(list[0].message().contains("no dual-source blending"));
    }
}
