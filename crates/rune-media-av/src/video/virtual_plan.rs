//! Pure virtual-clock sequential decode planning and grow-only drawn-size capping.
//!
//! Shared by the macOS `AVAssetReader` sequential decoder and cross-platform unit tests.

/// Tolerance in seconds for matching a sample's presentation window against a target timestamp
/// (0.1 ms: well above 600 kHz `CMTime` rounding and well below any video frame interval).
pub(crate) const TIME_EPS: f64 = 1e-4;

/// Maximum forward gap (in nominal frame intervals) to step through sequentially instead of
/// reopening the reader at a new `timeRange`. Covers 1x..4x playback and short forward hops
/// while re-seeking promptly on large timeline jumps.
pub(crate) const MAX_FORWARD_STEP_FRAMES: f64 = 12.0;

/// Grow-only drawn-size bound for virtual-clock video decodes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DrawnCap {
    /// Longest-edge pixel bound currently configured on the decoder (`None` until first decode).
    max_side: Option<u32>,
}

impl DrawnCap {
    /// Computes the requested longest-edge pixel bound for `drawn_px` against `natural`, clamped
    /// to `1..=natural.0.max(natural.1)` (`None` or zero-dimension bounds request full `natural`).
    pub(crate) fn requested_max_side(natural: (u32, u32), drawn_px: Option<(u32, u32)>) -> u32 {
        let natural_max = natural.0.max(natural.1).max(1);
        match drawn_px {
            Some((w, h)) if w > 0 && h > 0 => w.max(h).min(natural_max).max(1),
            _ => natural_max,
        }
    }

    /// Resolves the target raw decode dimensions for a surface drawn at `drawn_px` (or `None` for
    /// uncapped natural size) against the clip's natural dimensions `natural`.
    ///
    /// Returns `(target_size, reconfigured)` where `target_size` preserves aspect ratio and never
    /// upscales above `natural`, and `reconfigured` is `true` only on first use or when the
    /// requested bound strictly grows past the currently configured bound.
    pub(crate) fn resolve(
        &mut self,
        natural: (u32, u32),
        drawn_px: Option<(u32, u32)>,
    ) -> ((u32, u32), bool) {
        let natural_max = natural.0.max(natural.1).max(1);
        let requested = Self::requested_max_side(natural, drawn_px);
        let reconfigured = match self.max_side {
            None => {
                self.max_side = Some(requested);
                true
            }
            Some(prev) if requested > prev => {
                self.max_side = Some(requested);
                true
            }
            Some(_) => false,
        };
        let active = self.max_side.unwrap_or(natural_max);
        let target = rune_image::scaled_dimensions(natural.0, natural.1, active);
        (target, reconfigured)
    }

    /// Currently configured longest-edge pixel bound, if any.
    pub(crate) const fn max_side(self) -> Option<u32> {
        self.max_side
    }
}

/// A decoded video sample yielded by a sequential reader stream.
#[derive(Clone, Debug)]
pub(crate) struct TimedSample<F> {
    pub pts: f64,
    /// Exclusive end timestamp `pts + duration` when the stream reports a positive finite duration.
    pub end: Option<f64>,
    pub frame: F,
}

impl<F> TimedSample<F> {
    /// Whether this sample's reported presentation interval covers `target_at`.
    pub(crate) fn covers(&self, target_at: f64) -> bool {
        self.pts <= target_at + TIME_EPS
            && self.end.is_some_and(|end| target_at < end - TIME_EPS)
    }
}

/// Sequential video sample stream (implemented by macOS `AVAssetReader` and by test mocks).
pub(crate) trait SampleStream<F> {
    /// Decodes the next video sample, returning `Ok(None)` at end of stream.
    fn next_sample(&mut self) -> Result<Option<TimedSample<F>>, String>;
}

/// Forward-reading sequential decoder positioned at virtual playback time.
///
/// Reuses one open stream across sequential forward pulls (including 2x/4x rates and short forward
/// hops), re-seeking only on backward seeks, loops, large forward jumps, or grow-only drawn-size
/// reconfiguration.
pub(crate) struct SequentialDecoder<F, S> {
    stream: Option<S>,
    current: Option<TimedSample<F>>,
    next: Option<TimedSample<F>>,
    eof: bool,
    cap: DrawnCap,
}

impl<F: Clone, S: SampleStream<F>> Default for SequentialDecoder<F, S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<F: Clone, S: SampleStream<F>> SequentialDecoder<F, S> {
    pub(crate) fn new() -> Self {
        Self {
            stream: None,
            current: None,
            next: None,
            eof: false,
            cap: DrawnCap::default(),
        }
    }

    /// Drops the open stream and any cached lookahead without resetting the grow-only size cap.
    pub(crate) fn reset_stream(&mut self) {
        self.stream = None;
        self.current = None;
        self.next = None;
        self.eof = false;
    }

    /// Decodes `(frame, pts)` for `target_at`, opening or re-seeking `open_stream(start, size)`
    /// only when required.
    pub(crate) fn decode(
        &mut self,
        natural: (u32, u32),
        target_at: f64,
        frame_step: f64,
        drawn_px: Option<(u32, u32)>,
        mut open_stream: impl FnMut(f64, (u32, u32)) -> Result<S, String>,
    ) -> Result<(F, f64), String> {
        let target_at = if target_at.is_finite() { target_at.max(0.0) } else { 0.0 };
        let step = if frame_step.is_finite() && frame_step > 0.0 {
            frame_step
        } else {
            super::DEFAULT_FRAME
        };
        let (target_size, reconfigured) = self.cap.resolve(natural, drawn_px);
        if reconfigured {
            self.reset_stream();
        }

        let need_reopen = if self.stream.is_none() {
            true
        } else if let Some(cur) = &self.current {
            if target_at < cur.pts - TIME_EPS {
                true
            } else if self.eof {
                false
            } else {
                let anchor = cur.end.unwrap_or(cur.pts + step);
                (target_at - anchor) > MAX_FORWARD_STEP_FRAMES * step
            }
        } else {
            true
        };

        if need_reopen {
            self.seek_stream(target_at, step, target_size, &mut open_stream)?;
        }

        self.advance_to(target_at)?;

        match &self.current {
            Some(cur) => Ok((cur.frame.clone(), cur.pts)),
            None => Err("video reader produced no frames".into()),
        }
    }

    fn seek_stream(
        &mut self,
        target_at: f64,
        step: f64,
        target_size: (u32, u32),
        open_stream: &mut impl FnMut(f64, (u32, u32)) -> Result<S, String>,
    ) -> Result<(), String> {
        // `target_at` is the middle of the target frame (`(i + 0.5) * step`). Starting at
        // `(target_at - 0.5 * step).max(0.0)` lands right on a keyframe's PTS when seeking onto a
        // keyframe so AVFoundation avoids decoding the preceding GOP.
        let start = (target_at - 0.5 * step).max(0.0);
        self.open_at(start, target_size, open_stream)?;
        let first = self.pull_from_stream()?;
        let missed = match &first {
            None => start > 0.0,
            Some(s) => s.pts > target_at + TIME_EPS && start > 0.0,
        };
        if !missed {
            self.current = first;
            return Ok(());
        }
        // Retry with a two-frame safety margin for edit lists, PTS rounding, or tail frames.
        let earlier = (target_at - 2.0 * step).max(0.0);
        self.open_at(earlier, target_size, open_stream)?;
        let retry = self.pull_from_stream()?;
        let still_missed = match &retry {
            None => earlier > 0.0,
            Some(s) => s.pts > target_at + TIME_EPS && earlier > 0.0,
        };
        if !still_missed {
            self.current = retry;
            return Ok(());
        }
        // Long-duration VFR hold frame: fall back to the start of the clip.
        self.open_at(0.0, target_size, open_stream)?;
        self.current = self.pull_from_stream()?;
        Ok(())
    }

    fn open_at(
        &mut self,
        start: f64,
        target_size: (u32, u32),
        open_stream: &mut impl FnMut(f64, (u32, u32)) -> Result<S, String>,
    ) -> Result<(), String> {
        self.reset_stream();
        self.stream = Some(open_stream(start, target_size)?);
        Ok(())
    }

    fn pull_from_stream(&mut self) -> Result<Option<TimedSample<F>>, String> {
        let Some(stream) = self.stream.as_mut() else {
            self.eof = true;
            return Ok(None);
        };
        match stream.next_sample()? {
            Some(sample) => Ok(Some(sample)),
            None => {
                self.eof = true;
                Ok(None)
            }
        }
    }

    fn advance_to(&mut self, target_at: f64) -> Result<(), String> {
        if let Some(cur) = &self.current {
            let next_after = self.next.as_ref().is_none_or(|n| n.pts > target_at + TIME_EPS);
            if cur.covers(target_at) && next_after {
                return Ok(());
            }
            if self.next.as_ref().is_some_and(|n| n.pts > target_at + TIME_EPS) {
                return Ok(());
            }
            if self.eof {
                return Ok(());
            }
        }

        loop {
            let cand = match self.next.take() {
                Some(buffered) => Some(buffered),
                None => self.pull_from_stream()?,
            };
            let Some(cand) = cand else {
                return Ok(());
            };
            match &self.current {
                None => {
                    let done = cand.pts > target_at + TIME_EPS || cand.covers(target_at);
                    self.current = Some(cand);
                    if done {
                        return Ok(());
                    }
                }
                Some(_) => {
                    if cand.pts <= target_at + TIME_EPS {
                        let done = cand.covers(target_at);
                        self.current = Some(cand);
                        if done {
                            return Ok(());
                        }
                    } else {
                        self.next = Some(cand);
                        return Ok(());
                    }
                }
            }
        }
    }
}

/// Validated byte layout for copying a packed or strided 32-bit BGRA plane from a locked buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BgraPlaneLayout {
    pub width: u32,
    pub height: u32,
    pub row_bytes: usize,
    pub stride: usize,
    pub total: usize,
    /// Span in bytes from `base` through the last active pixel byte `(height - 1) * stride + row_bytes`.
    pub active_span: usize,
}

/// Validates dimensions, stride, and base address for a 32-bit BGRA plane before slicing active
/// rows (`[y * stride .. y * stride + row_bytes]`).
pub(crate) fn validate_bgra_plane(
    base_addr: usize,
    w: usize,
    h: usize,
    stride: usize,
) -> Result<BgraPlaneLayout, String> {
    let row_bytes = w.checked_mul(4).ok_or("BGRA row width overflow")?;
    if w == 0 || h == 0 || base_addr == 0 || stride < row_bytes {
        return Err("decoded an empty or invalid CVPixelBuffer".into());
    }
    let width = u32::try_from(w).map_err(|_| "BGRA buffer size overflow".to_owned())?;
    let height = u32::try_from(h).map_err(|_| "BGRA buffer size overflow".to_owned())?;
    let total = row_bytes.checked_mul(h).ok_or("BGRA buffer size overflow")?;
    let active_span = (h - 1)
        .checked_mul(stride)
        .and_then(|off| off.checked_add(row_bytes))
        .filter(|&span| stride <= isize::MAX as usize && span <= isize::MAX as usize)
        .ok_or("BGRA buffer stride overflow")?;
    if base_addr.checked_add(active_span).is_none() {
        return Err("BGRA buffer stride overflow".into());
    }
    Ok(BgraPlaneLayout {
        width,
        height,
        row_bytes,
        stride,
        total,
        active_span,
    })
}

/// Copies `h` rows of `w` packed 32-bit BGRA pixels from a strided native pixel buffer at `base`
/// into a tightly packed `Vec<u8>`, returning `(layout, pixels)`.
///
/// # Safety
///
/// If `base` is non-null and the layout is valid, `base` must remain readable for the active pixel
/// bytes `[y * stride .. y * stride + w * 4]` of every row `y in 0..h` for the duration of this
/// call. Inter-row padding `[y * stride + w * 4 .. (y + 1) * stride]` and trailing bytes past
/// `(h - 1) * stride + w * 4` are never sliced or read.
#[allow(unsafe_code)]
pub(crate) unsafe fn copy_strided_bgra(
    base: *const u8,
    w: usize,
    h: usize,
    stride: usize,
) -> Result<(BgraPlaneLayout, Vec<u8>), String> {
    let layout = validate_bgra_plane(base.addr(), w, h, stride)?;
    debug_assert!(layout.total <= layout.active_span);
    let mut out = Vec::new();
    out.try_reserve_exact(layout.total)
        .map_err(|_| "BGRA buffer allocation failed".to_owned())?;
    let (chunk_rows, chunk_bytes) = if layout.stride == layout.row_bytes {
        (1, layout.total)
    } else {
        (h, layout.row_bytes)
    };
    for y in 0..chunk_rows {
        // SAFETY: `validate_bgra_plane` verified `base` is non-null, `active_span <= isize::MAX`,
        // and `base.addr() + active_span` does not wrap; the caller guarantees active pixel bytes
        // `[y * stride .. y * stride + row_bytes]` are initialized and readable for every row.
        // When `stride == row_bytes`, `chunk_bytes == total == active_span` with zero padding;
        // when `stride > row_bytes`, each slice covers only active pixels and never spans
        // inter-row or past-last-row padding.
        let src_row =
            unsafe { std::slice::from_raw_parts(base.add(y * layout.stride), chunk_bytes) };
        out.extend_from_slice(src_row);
    }
    debug_assert_eq!(out.len(), layout.total);
    Ok((layout, out))
}

#[cfg(test)]
#[path = "virtual_plan_tests.rs"]
mod tests;
