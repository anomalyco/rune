//! Windfoil's subpixel (dual-source) pipeline for the window ([`Lcd`]): started the first frame
//! text draws subpixel masks, taken immediately from `DevicePipelineCache` on a hit, else built
//! on a background thread (including shipped DXBC PSO creation on Windows) while subpixel text
//! draws grayscale.

use super::*;

/// Windfoil's subpixel pipeline for the window, built the first frame text draws subpixel masks
/// (`FontSmoothing::WindfoilRgb`, `ClearType`) on a Windfoil renderer whose device blends by a
/// second output. Layers keep the plain pipeline, so text in them draws grayscale.
pub enum Lcd {
    Unbuilt,
    /// Pipeline creation (shipped DXBC PSO or WGSL compilation) runs on a background thread so
    /// the UI thread never stalls inside `FrameStage::GlyphAtlas`; subpixel text draws grayscale
    /// meanwhile and switches as soon as `frame_wake` triggers the next frame.
    #[cfg(not(target_arch = "wasm32"))]
    Building(std::sync::mpsc::Receiver<Result<wgpu::RenderPipeline, String>>),
    Built(wgpu::RenderPipeline),
    /// It can't be built here: subpixel text draws grayscale from now on.
    Refused,
}

impl Renderer {
    /// Whether this frame's subpixel text can blend by channel, starting the pipeline the first
    /// time it's asked: taken from `DevicePipelineCache` in O(1) when already cached, else built on
    /// a background thread (even when DXBC matches on Windows) which notifies `frame_wake` when
    /// ready. Until then subpixel text draws grayscale. `want`: this frame's text draws subpixel
    /// masks. A compile already running is collected either way, since text draws grayscale while
    /// it runs.
    pub fn lcd_ready(&mut self, device: &wgpu::Device, want: bool) -> bool {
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
            let (sent, done) = std::sync::mpsc::channel();
            let (device, wake) = (device.clone(), self.frame_wake.clone());
            std::thread::Builder::new()
                .name("rune-subpixel-shader".into())
                .spawn(move || {
                    #[cfg(target_os = "windows")]
                    if let Some((_shaders, pipeline)) = dxbc::uber_dual(&device, |shader| {
                        lcd_pipeline(&device, &layout, format, entry, shader)
                    }) {
                        if let Some(c) = &device_cache {
                            c.put_lcd_pipeline(lcd_key, pipeline.clone());
                        }
                        sent.send(Ok(pipeline)).ok();
                        if let Some(wake) = wake { wake.notify(); }
                        return;
                    }
                    let built = if let Some(shaders) = device_cache.as_ref().and_then(|c| c.get_lcd_shader(false)) {
                        crate::shader_check::checked_sync(&device, || lcd_pipeline(&device, &layout, format, entry, &shaders))
                            .map(|pipeline| (shaders, pipeline))
                            .map_err(String::from)
                    } else {
                        match dual_wgsl() {
                            Some(wgsl) => compile(&device, &wgsl, |shader| lcd_pipeline(&device, &layout, format, entry, shader)),
                            None => Err("shader.wgsl's fragment entry moved".into()),
                        }
                    };
                    let pipeline = built.map(|(shaders, pipeline)| {
                        if let Some(c) = &device_cache {
                            c.put_lcd_shader(false, shaders);
                            c.put_lcd_pipeline(lcd_key, pipeline.clone());
                        }
                        cache::flush_pipeline_cache_async(&device);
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
        self.lcd = Lcd::Built(pipeline);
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
