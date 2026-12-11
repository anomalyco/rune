//! Windfoil's subpixel (dual-source) pipeline for the window ([`Lcd`]): started the first frame
//! text draws subpixel masks, taken immediately from `DevicePipelineCache` on a hit, else built
//! on a background thread (including shipped DXBC PSO creation on Windows) while subpixel text
//! draws grayscale.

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
    pipeline: wgpu::RenderPipeline,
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
    device: wgpu::Device,
    layout: wgpu::PipelineLayout,
    format: wgpu::TextureFormat,
    entry: &'static str,
    cached_wgsl_shaders: Option<dxbc::Shaders>,
    lcd_key: crate::pipelines::cache::LcdPipelineKey,
    #[cfg(target_os = "windows")]
    use_dxbc: bool,
    cancel: Arc<AtomicBool>,
    sent: mpsc::Sender<Result<LcdBuildOutput, String>>,
    wake: Option<Arc<rune_core::live::Wake>>,
}

#[cfg(not(target_arch = "wasm32"))]
fn run_lcd_worker(job: LcdBuildJob) {
    if job.cancel.load(Ordering::Acquire) {
        return;
    }
    #[cfg(target_os = "windows")]
    if job.use_dxbc
        && let Some((_shaders, pipeline)) = dxbc::uber_dual(&job.device, |shader| {
            lcd_pipeline(&job.device, &job.layout, job.format, job.entry, shader)
        })
    {
        if job.cancel.load(Ordering::Acquire) {
            return;
        }
        let out = LcdBuildOutput {
            lcd_key: job.lcd_key,
            shaders: None,
            pipeline,
        };
        if job.sent.send(Ok(out)).is_ok()
            && let Some(wake) = job.wake
        {
            wake.notify();
        }
        return;
    }
    if job.cancel.load(Ordering::Acquire) {
        return;
    }
    let built = if let Some(shaders) = job.cached_wgsl_shaders {
        crate::shader_check::checked_sync(&job.device, || {
            lcd_pipeline(&job.device, &job.layout, job.format, job.entry, &shaders)
        })
        .map(|pipeline| (shaders, pipeline))
        .map_err(String::from)
    } else {
        match dual_wgsl() {
            Some(wgsl) => compile(&job.device, &wgsl, |shader| {
                lcd_pipeline(&job.device, &job.layout, job.format, job.entry, shader)
            }),
            None => Err("shader.wgsl's fragment entry moved".into()),
        }
    };
    if job.cancel.load(Ordering::Acquire) {
        return;
    }
    let result = built.map(|(shaders, pipeline)| LcdBuildOutput {
        lcd_key: job.lcd_key,
        shaders: Some(shaders),
        pipeline,
    });
    // Only notify wake if a live receiver took the result; dropped/cancelled receivers never wake.
    if job.sent.send(result).is_ok()
        && let Some(wake) = job.wake
    {
        wake.notify();
    }
}

/// Windfoil's subpixel pipeline for the window, built the first frame text draws subpixel masks
/// (`FontSmoothing::WindfoilRgb`, `ClearType`) on a Windfoil renderer whose device blends by a
/// second output. Layers keep the plain pipeline, so text in them draws grayscale.
pub enum Lcd {
    Unbuilt,
    /// Pipeline creation (shipped DXBC PSO or WGSL compilation) runs on a background thread so
    /// the UI thread never stalls inside `FrameStage::GlyphAtlas`; subpixel text draws grayscale
    /// meanwhile and switches as soon as `frame_wake` triggers the next frame.
    #[cfg(not(target_arch = "wasm32"))]
    Building(Box<LcdBuilding>),
    Built(wgpu::RenderPipeline),
    /// It can't be built here: subpixel text draws grayscale from now on.
    Refused,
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
    pub(crate) fn cancel_lcd_build(&mut self) {
        if matches!(self.lcd, Lcd::Building(_)) {
            self.replace_lcd(Lcd::Unbuilt);
        }
    }

    /// Non-blockingly reaps any finished `rune-subpixel-shader` worker threads.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn reap_lcd_workers(&mut self) {
        self.lcd_draining.reap_finished();
    }

    /// Whether this frame's subpixel text can blend by channel, starting the pipeline the first
    /// time it's asked: taken from `DevicePipelineCache` in O(1) when already cached, else built on
    /// a background thread (even when DXBC matches on Windows) which notifies `frame_wake` when
    /// ready. Until then subpixel text draws grayscale. `want`: this frame's text draws subpixel
    /// masks. A compile already running is collected either way, since text draws grayscale while
    /// it runs.
    pub fn lcd_ready(&mut self, device: &wgpu::Device, want: bool) -> bool {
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
            if matches!(self.lcd, Lcd::Built(_)) { self.lcd_built(); }
        }
        #[cfg(not(target_arch = "wasm32"))]
        let polled = if let Lcd::Building(job) = &self.lcd {
            match job.done.try_recv() {
                Ok(Ok(out)) => Some(Ok(out)),
                Ok(Err(why)) => Some(Err(why)),
                Err(mpsc::TryRecvError::Disconnected) => Some(Err("its compile ended without a pipeline".into())),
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
                        c.put_lcd_pipeline(out.lcd_key, out.pipeline.clone());
                    }
                    crate::pipelines::cache::flush_pipeline_cache_async(device);
                    self.replace_lcd(Lcd::Built(out.pipeline));
                    self.lcd_built();
                }
                Err(why) => self.replace_lcd(Self::refuse_lcd(&why)),
            }
        }
        want && matches!(self.lcd, Lcd::Built(_))
    }

    /// Subpixel text can blend by channel from now on: it switches at its next frame, on the CPU
    /// and the GPU together, which the window is asked for.
    fn lcd_built(&self) {
        rune_text::note_dual_source(true);
        if let Some(wake) = &self.frame_wake { wake.notify(); }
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
        rune_text::note_dual_source(false);
        Lcd::Refused
    }

    fn start_lcd(&self, device: &wgpu::Device) -> Result<Lcd, String> {
        use crate::pipelines::cache;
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
        let (layout, format, entry) = (self.layout.clone(), self.format, self.vertex_entry);
        #[cfg(target_arch = "wasm32")]
        {
            let wgsl = dual_wgsl().ok_or("shader.wgsl's fragment entry moved")?;
            let res = if let Some(shaders) = device_cache.as_ref().and_then(|c| c.get_lcd_shader(false)) {
                crate::shader_check::checked_sync(device, || lcd_pipeline(device, &layout, format, entry, &shaders))
                    .map(|pipeline| (shaders, pipeline))
                    .map_err(String::from)
            } else {
                compile(device, &wgsl, |shader| lcd_pipeline(device, &layout, format, entry, shader))
            };
            res.map(|(shaders, pipeline)| {
                if let Some(c) = &device_cache {
                    c.put_lcd_shader(false, shaders);
                    c.put_lcd_pipeline(lcd_key, pipeline.clone());
                }
                Lcd::Built(pipeline)
            })
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (sent, done) = mpsc::channel();
            let cancel = Arc::new(AtomicBool::new(false));
            #[cfg(target_os = "windows")]
            let use_dxbc = dxbc::enabled();
            let cached_wgsl_shaders = device_cache.as_ref().and_then(|c| c.get_lcd_shader(false));
            let job = LcdBuildJob {
                device: device.clone(),
                layout,
                format,
                entry,
                cached_wgsl_shaders,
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
                    objc2::rc::autoreleasepool(|_| run_lcd_worker(job));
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

    /// The subpixel pipeline compiled from WGSL now, on this thread, for the tools that capture
    /// its HLSL (`regen_dxbc`): it bypasses the shipped bytecode.
    #[doc(hidden)]
    pub fn compile_subpixel_now(&mut self, device: &wgpu::Device) -> Result<(), String> {
        let wgsl = dual_wgsl().ok_or("shader.wgsl's fragment entry moved")?;
        let (layout, format, entry) = (self.layout.clone(), self.format, self.vertex_entry);
        let (_, pipeline) = compile(device, &wgsl, |shader| lcd_pipeline(device, &layout, format, entry, shader))?;
        self.replace_lcd(Lcd::Built(pipeline));
        Ok(())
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

#[cfg(test)]
mod diagnostic_tests {
    use std::sync::{Arc, Mutex};
    use rune_core::diagnostic::{DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, tap_diagnostics};
    use super::Renderer;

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