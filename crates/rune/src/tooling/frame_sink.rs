//! In-process frame sink API for headless capture ([`FrameSink`], [`CapturedFrame`]).

/// One read-back frame delivered to a headless [`FrameSink`].
#[derive(Clone, Debug, PartialEq)]
pub struct CapturedFrame {
    /// Width in physical (device) pixels.
    pub width: u32,
    /// Height in physical (device) pixels.
    pub height: u32,
    /// Device pixels per window point (`width as f32 / scale` is the logical width).
    pub scale: f32,
    /// Zero-based index of this frame within the capture range (from `--start`, matching
    /// `frame_NNNN.png` numbering).
    pub index: usize,
    /// Virtual time in seconds when this frame was rendered.
    pub time_s: f64,
    /// Tightly packed straight (not premultiplied) sRGB RGBA8 bytes (`width * height * 4`,
    /// row-major from top-left).
    pub rgba: Vec<u8>,
}

impl CapturedFrame {
    /// Returns the tightly packed straight sRGB RGBA8 pixel bytes (`width * height * 4`).
    #[inline]
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// Physical pixel dimensions `(width, height)`.
    #[inline]
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

/// Stateful, fallible in-process receiver for headless captured frames.
///
/// Register a sink with [`App::frame_sink`](crate::App::frame_sink), or wrap a closure with
/// [`App::on_captured_frame`](crate::App::on_captured_frame) / [`frame_sink_fn`]. When a headless
/// run asks for a frame range (`--frames`, `--duration`, `--until-idle`, `--max-duration`,
/// `--video`, `--out`, or `--strip`), Rune delivers every frame in that range in order on a
/// dedicated writer thread off the render thread, instead of or beside `--video` ffmpeg and
/// `--out` PNG files.
///
/// Pure single-frame inspection runs (`--snap`, `--tree`, `--html`, `--list-*`, or `--frames 0`)
/// without a frame range leave the sink untouched without spawning a writer thread.
///
/// Returning `Err` from [`frame`](Self::frame) stops the writer thread without calling
/// [`finish`](Self::finish) and aborts the headless run with that message. When every captured
/// frame succeeds, Rune calls [`finish`](Self::finish) once after the final frame so encoders and
/// muxers can flush buffered output (such as B-frames or an MP4 `moov` atom).
pub trait FrameSink: Send + 'static {
    /// Consumes the next captured RGBA8 frame in order on the writer thread.
    fn frame(&mut self, frame: CapturedFrame) -> Result<(), String>;

    /// Flushes and finalizes the sink after all captured frames succeeded. Called at most once.
    fn finish(&mut self) -> Result<(), String> {
        Ok(())
    }
}

/// Closure adapter returned by [`frame_sink_fn`] implementing [`FrameSink`].
pub struct FnFrameSink<F>(F);

impl<F: FnMut(CapturedFrame) -> Result<(), String> + Send + 'static> FrameSink for FnFrameSink<F> {
    fn frame(&mut self, frame: CapturedFrame) -> Result<(), String> {
        (self.0)(frame)
    }
}

/// Wraps a fallible per-frame closure as a [`FrameSink`] whose [`FrameSink::finish`] returns
/// `Ok(())`.
pub fn frame_sink_fn<F>(f: F) -> FnFrameSink<F>
where
    F: FnMut(CapturedFrame) -> Result<(), String> + Send + 'static,
{
    FnFrameSink(f)
}
