//! In-process headless capture sink hooks (`App::frame_sink`, `App::on_captured_frame`).

use crate::tooling::{CapturedFrame, FrameSink, GpuFrameSink, frame_sink_fn};

use super::App;

impl<S: 'static> App<S> {
    /// Registers a stateful, fallible [`FrameSink`] to receive every read-back RGBA8 frame of a
    /// headless frame-range run (`--frames`, `--duration`, `--until-idle`, `--max-duration`,
    /// `--video`, `--out`, or `--strip`) on a dedicated writer thread off the render thread.
    ///
    /// Also delivers every stepped frame synchronously when driving the app via
    /// [`HeadlessStepper`](crate::tooling::HeadlessStepper). Works without ffmpeg installed (for
    /// example `--frames 60` needs no `--video` or `--out`), and can also run alongside
    /// `--video`, `--out`, `--strip`, `--snap`, or `--desktop`. Pure `--snap`, `--tree`,
    /// `--html`, `--list-*`, and `--frames 0` runs leave the sink untouched. Ignored in
    /// windowed, web, and mobile runs. Calling this again replaces the previous sink.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, CapturedFrame, FrameSink, el};
    ///
    /// struct MyEncoder { count: usize }
    /// impl FrameSink for MyEncoder {
    ///     fn frame(&mut self, frame: CapturedFrame) -> Result<(), String> {
    ///         self.count += 1;
    ///         let _bytes = frame.rgba();
    ///         Ok(())
    ///     }
    ///     fn finish(&mut self) -> Result<(), String> {
    ///         Ok(())
    ///     }
    /// }
    ///
    /// let spec = AppSpec::new("Demo", (640.0, 360.0), || (), |_, _| el());
    /// App::new(spec)
    ///     .frame_sink(MyEncoder { count: 0 })
    ///     .run();
    /// ```
    pub fn frame_sink(mut self, sink: impl FrameSink) -> Self {
        self.frame_sink = Some(Box::new(sink));
        self
    }

    /// Shorthand for [`App::frame_sink`] using a fallible per-frame closure via
    /// [`frame_sink_fn`].
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// let spec = AppSpec::new("Demo", (640.0, 360.0), || (), |_, _| el());
    /// App::new(spec)
    ///     .on_captured_frame(|frame| {
    ///         assert_eq!(frame.rgba.len(), (frame.width * frame.height * 4) as usize);
    ///         Ok(())
    ///     })
    ///     .run();
    /// ```
    pub fn on_captured_frame(
        self,
        f: impl FnMut(CapturedFrame) -> Result<(), String> + Send + 'static,
    ) -> Self {
        self.frame_sink(frame_sink_fn(f))
    }

    /// Registers a pull-based [`GpuFrameSink`] for zero-readback GPU-resident headless capture
    /// (for example into `IOSurface` / `CVPixelBuffer` textures for VideoToolbox encoding in
    /// `Rgba8Unorm*`, `Bgra8Unorm*`, `Rgb10a2Unorm`, or `Rgba16Float`).
    ///
    /// Also drives every stepped frame synchronously when running via
    /// [`HeadlessStepper`](crate::tooling::HeadlessStepper). Follows the same frame-range
    /// triggers as [`App::frame_sink`] (`--frames`, `--duration`, `--until-idle`,
    /// `--max-duration`, `--video`, `--out`, or `--strip`) on single-window and `--window KEY`
    /// headless runs. Skips CPU readback and staging buffer allocation unless `--out`, `--strip`,
    /// `--snap`, `--video`, `--first-pixels`, or a companion CPU [`FrameSink`] is also active.
    /// Ignored on `--desktop`, windowed, web, and mobile runs. Calling this again replaces the
    /// previous GPU sink.
    pub fn gpu_frame_sink(mut self, sink: impl GpuFrameSink) -> Self {
        self.gpu_frame_sink = Some(Box::new(sink));
        self
    }
}
