//! Bounded live video recording (`record.start` / `record.stop`) for `--inspect-socket`.
//!
//! Enforces strict output path validation (zero `..` traversal, no NUL/control characters,
//! symlink refusal, allowlisted media extensions), hard frame/duration/byte/resolution caps,
//! bounded off-UI-thread frame queuing, and last-frame repeat on capture stalls so real-time
//! pacing stays accurate without blocking the UI thread.

use std::path::{Path, PathBuf};

use rune_json::{Value, json};

mod path_guard;
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)), allow(dead_code))]
#[cfg_attr(target_os = "android", allow(dead_code))]
mod worker;

pub(crate) use path_guard::{
    ffmpeg_local_output_arg, validate_output_path, validate_recording_path,
};
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) use path_guard::{
    PrivateStagingDir, check_output_target, open_new_guarded_file, prepare_guarded_output_path,
};
#[cfg(all(test, unix, not(target_arch = "wasm32")))]
pub(crate) use path_guard::check_output_target_with_roots_for_test;
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(any(target_os = "android", not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))), allow(unused_imports))]
pub(crate) use path_guard::{check_output_target_for, write_guarded_file};
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)), allow(unused_imports))]
#[cfg_attr(target_os = "android", allow(unused_imports))]
pub(crate) use worker::LiveRecorder;

/// Default recording frame rate (frames per second).
pub(crate) const DEFAULT_RECORD_FPS: f64 = 30.0;
/// Minimum allowed recording frame rate.
pub(crate) const MIN_RECORD_FPS: f64 = 1.0;
/// Maximum allowed recording frame rate.
pub(crate) const MAX_RECORD_FPS: f64 = 60.0;
/// Default recording duration cap (seconds).
pub(crate) const DEFAULT_RECORD_MAX_DURATION_S: f64 = 60.0;
/// Minimum allowed recording duration cap (seconds).
pub(crate) const MIN_RECORD_MAX_DURATION_S: f64 = 0.1;
/// Hard ceiling on recording duration (seconds).
pub(crate) const MAX_RECORD_DURATION_S: f64 = 300.0;
/// Hard ceiling on recorded frames per session.
pub(crate) const MAX_RECORD_FRAMES: u64 = 18_000;
/// Minimum configurable encoded output byte cap (64 KiB).
pub(crate) const MIN_RECORD_BYTES: u64 = 64 * 1024;
/// Default encoded output byte cap (128 MiB).
pub(crate) const DEFAULT_RECORD_MAX_BYTES: u64 = 128 * 1024 * 1024;
/// Hard ceiling on encoded output bytes (512 MiB).
pub(crate) const MAX_RECORD_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum pixel area per recorded frame (`4096 * 4096`) to bound RGBA buffers.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) const MAX_RECORD_FRAME_PIXELS: u64 = 4096 * 4096;
/// Maximum concurrent active live recordings across one inspector server.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) const MAX_ACTIVE_RECORDINGS: usize = 4;
/// Bounded frame queue depth between the UI thread and the encoder worker thread.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) const RECORD_QUEUE_DEPTH: usize = 4;

/// Supported live recording output container formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecordFormat {
    Mp4,
    Mov,
    Webm,
    Gif,
}

impl RecordFormat {
    pub(crate) fn from_extension(ext: &str) -> Option<Self> {
        // ASCII case-insensitive match without lower-casing a copy of `ext`.
        [Self::Mp4, Self::Mov, Self::Webm, Self::Gif].into_iter().find(|f| ext.eq_ignore_ascii_case(f.as_str()))
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mov => "mov",
            Self::Webm => "webm",
            Self::Gif => "gif",
        }
    }
}

/// Validated configuration for a bounded live recording session.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RecordConfig {
    pub(crate) path: PathBuf,
    pub(crate) format: RecordFormat,
    pub(crate) fps: f64,
    pub(crate) max_duration_s: f64,
    pub(crate) max_frames: u64,
    pub(crate) max_bytes: u64,
    pub(crate) seekable: bool,
}

/// Builds `ffmpeg` CLI arguments for raw RGBA frames piped on stdin.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn ffmpeg_args_for_recording(
    path: &Path,
    format: RecordFormat,
    size: (u32, u32),
    fps: f64,
    seekable: bool,
) -> Result<Vec<String>, String> {
    match format {
        RecordFormat::Mp4 | RecordFormat::Mov | RecordFormat::Webm => {
            let mut args = crate::tooling::record::ffmpeg_args(path, size, fps, seekable)?;
            let mut replaced = false;
            for arg in &mut args {
                if arg == "-y" {
                    arg.clear();
                    arg.push_str("-n");
                    replaced = true;
                }
            }
            if !replaced {
                let mut prefixed = Vec::with_capacity(args.len() + 1);
                prefixed.push("-n".to_owned());
                prefixed.extend(args);
                args = prefixed;
            }
            Ok(args)
        }
        RecordFormat::Gif => Ok(vec![
            "-hide_banner".to_owned(),
            "-loglevel".to_owned(),
            "error".to_owned(),
            "-nostdin".to_owned(),
            "-n".to_owned(),
            "-f".to_owned(),
            "rawvideo".to_owned(),
            "-pix_fmt".to_owned(),
            "rgba".to_owned(),
            "-s".to_owned(),
            format!("{}x{}", size.0, size.1),
            "-r".to_owned(),
            fps.to_string(),
            "-i".to_owned(),
            "-".to_owned(),
            "-vf".to_owned(),
            "split[s0][s1];[s0]palettegen=stats_mode=diff[p];[s1][p]paletteuse=dither=bayer"
                .to_owned(),
            "-loop".to_owned(),
            "0".to_owned(),
            ffmpeg_local_output_arg(path),
        ]),
    }
}

/// Which safety cap ended a live recording automatically.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) enum RecordCapReason {
    MaxFrames,
    MaxDuration,
    MaxBytes,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl RecordCapReason {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::MaxFrames => "maxFrames",
            Self::MaxDuration => "maxDuration",
            Self::MaxBytes => "maxBytes",
        }
    }
}

/// Final summary returned by `record.stop`.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct RecordStopSummary {
    pub(crate) window: String,
    pub(crate) path: PathBuf,
    pub(crate) format: RecordFormat,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) fps: f64,
    pub(crate) frames: u64,
    pub(crate) repeated_frames: u64,
    pub(crate) dropped_frames: u64,
    pub(crate) bytes: u64,
    pub(crate) capped: bool,
    pub(crate) cap_reason: Option<RecordCapReason>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl RecordStopSummary {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "window": &self.window,
            "path": self.path.to_string_lossy(),
            "format": self.format.as_str(),
            "width": self.width,
            "height": self.height,
            "fps": self.fps,
            "frames": self.frames,
            "repeatedFrames": self.repeated_frames,
            "droppedFrames": self.dropped_frames,
            "bytes": self.bytes,
            "capped": self.capped,
            "capReason": self.cap_reason.map(RecordCapReason::as_str),
        })
    }
}

/// Blits or clips an RGBA8 source frame into a caller-owned tightly packed `(dst_w, dst_h)`
/// buffer so a window resize mid-recording never panics, corrupts the `ffmpeg` rawvideo stream,
/// or reallocates a multi-megabyte buffer per frame.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn fit_rgba_frame_into(
    src: &[u8],
    src_size: (u32, u32),
    dst_size: (u32, u32),
    out: &mut Vec<u8>,
) {
    let expected = (dst_size.0 as usize)
        .saturating_mul(dst_size.1 as usize)
        .saturating_mul(4);
    out.clear();
    if src_size == dst_size && src.len() == expected {
        out.extend_from_slice(src);
        return;
    }
    out.resize(expected, 0);
    let copy_w = src_size.0.min(dst_size.0) as usize;
    let copy_h = src_size.1.min(dst_size.1) as usize;
    let src_stride = (src_size.0 as usize).saturating_mul(4);
    let dst_stride = (dst_size.0 as usize).saturating_mul(4);
    let row_bytes = copy_w.saturating_mul(4);
    if row_bytes == 0 || src_stride == 0 || dst_stride == 0 {
        return;
    }
    for y in 0..copy_h {
        let s_off = y.saturating_mul(src_stride);
        let d_off = y.saturating_mul(dst_stride);
        if s_off + row_bytes <= src.len() && d_off + row_bytes <= out.len() {
            out[d_off..d_off + row_bytes].copy_from_slice(&src[s_off..s_off + row_bytes]);
        }
    }
}

#[cfg(test)]
pub(crate) fn fit_rgba_frame(
    src: &[u8],
    src_size: (u32, u32),
    dst_size: (u32, u32),
) -> Vec<u8> {
    let mut out = Vec::new();
    fit_rgba_frame_into(src, src_size, dst_size, &mut out);
    out
}
