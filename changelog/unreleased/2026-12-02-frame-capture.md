- **Frame pixel readback for screenshots.** `Tx::capture_frame` and `Tx::capture_frame_rect`
  read back the next rendered frame (full window or a window-points rectangle clamped and rounded
  out to whole device pixels) and deliver straight sRGB RGBA8 `FramePixels` (with
  `FramePixels::to_png()`) or `CaptureError` on a later frame without stalling the UI thread.
  Copies the rendered frame texture (including any custom `Compositor` output) across wgpu,
  native Metal, CPU-first, overlay, headless, and web hosts, and answers pending requests with
  `CaptureError::WindowClosed` or `CaptureError::DeviceLost` on teardown or device loss.
