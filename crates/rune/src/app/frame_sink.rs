//! In-process headless capture sink hooks (`App::frame_sink`, `App::on_captured_frame`).

use crate::tooling::{CapturedFrame, FrameSink, frame_sink_fn};

use super::App;

impl<S: 'static> App<S> {
    /// Registers a stateful, fallible [`FrameSink`] to receive every read-back RGBA8 frame of a
    /// headless frame-range run (`--frames`, `--duration`, `--until-idle`, `--max-duration`,
    /// `--video`, `--out`, or `--strip`) on a dedicated writer thread off the render thread.
    ///
    /// Works without ffmpeg installed (for example `--frames 60` needs no `--video` or `--out`),
    /// and can also run alongside `--video`, `--out`, `--strip`, `--snap`, or `--desktop`. Pure
    /// `--snap`, `--tree`, `--html`, `--list-*`, and `--frames 0` runs leave the sink untouched.
    /// Ignored in windowed, web, and mobile runs. Calling this again replaces the previous sink.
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
}
