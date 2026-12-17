//! Bounded live video recording (`record.start` / `record.stop`) for `--inspect-socket`.
//!
//! Enforces strict output path validation (zero `..` traversal, no NUL/control characters,
//! symlink refusal, allowlisted media extensions), hard frame/duration/byte/resolution caps,
//! bounded off-UI-thread frame queuing, and last-frame repeat on capture stalls so real-time
//! pacing stays accurate without blocking the UI thread.

use std::path::{Path, PathBuf};

use rune_json::{Value, json};

#[doc(hidden)] pub mod path_guard;
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
#[cfg_attr(target_os = "android", allow(dead_code))]
#[doc(hidden)] pub mod worker;

#[doc(hidden)] pub use path_guard::{
    ffmpeg_local_output_arg, validate_output_path, validate_recording_path,
};
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub use path_guard::{
    PrivateStagingDir, check_output_target, open_new_guarded_file, prepare_guarded_output_path,
};
#[cfg(all(any(test, feature = "test-hooks"), unix, not(target_arch = "wasm32")))]
#[doc(hidden)] pub use path_guard::check_output_target_with_roots_for_test;
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(any(target_os = "android", not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(unused_imports))]
#[doc(hidden)] pub use path_guard::{check_output_target_for, write_guarded_file};
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(unused_imports))]
#[cfg_attr(target_os = "android", allow(unused_imports))]
#[doc(hidden)] pub use worker::LiveRecorder;

/// Default recording frame rate (frames per second).
#[doc(hidden)] pub const DEFAULT_RECORD_FPS: f64 = 30.0;
/// Minimum allowed recording frame rate.
#[doc(hidden)] pub const MIN_RECORD_FPS: f64 = 1.0;
/// Maximum allowed recording frame rate.
#[doc(hidden)] pub const MAX_RECORD_FPS: f64 = 60.0;
/// Default recording duration cap (seconds).
#[doc(hidden)] pub const DEFAULT_RECORD_MAX_DURATION_S: f64 = 60.0;
/// Minimum allowed recording duration cap (seconds).
#[doc(hidden)] pub const MIN_RECORD_MAX_DURATION_S: f64 = 0.1;
/// Hard ceiling on recording duration (seconds).
#[doc(hidden)] pub const MAX_RECORD_DURATION_S: f64 = 300.0;
/// Hard ceiling on recorded frames per session.
#[doc(hidden)] pub const MAX_RECORD_FRAMES: u64 = 18_000;
/// Minimum configurable encoded output byte cap (64 KiB).
#[doc(hidden)] pub const MIN_RECORD_BYTES: u64 = 64 * 1024;
/// Default encoded output byte cap (128 MiB).
#[doc(hidden)] pub const DEFAULT_RECORD_MAX_BYTES: u64 = 128 * 1024 * 1024;
/// Hard ceiling on encoded output bytes (512 MiB).
#[doc(hidden)] pub const MAX_RECORD_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum pixel area per recorded frame (`4096 * 4096`) to bound RGBA buffers.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const MAX_RECORD_FRAME_PIXELS: u64 = 4096 * 4096;
/// Maximum concurrent active live recordings across one inspector server.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const MAX_ACTIVE_RECORDINGS: usize = 4;
/// Bounded frame queue depth between the UI thread and the encoder worker thread.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const RECORD_QUEUE_DEPTH: usize = 4;

/// Supported live recording output container formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum RecordFormat {
    Mp4,
    Mov,
    Webm,
    Gif,
}

impl RecordFormat {
    #[doc(hidden)] pub fn from_extension(ext: &str) -> Option<Self> {
        // ASCII case-insensitive match without lower-casing a copy of `ext`.
        [Self::Mp4, Self::Mov, Self::Webm, Self::Gif].into_iter().find(|f| ext.eq_ignore_ascii_case(f.as_str()))
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub const fn as_str(self) -> &'static str {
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
#[doc(hidden)] pub struct RecordConfig {
    #[doc(hidden)] pub path: PathBuf,
    #[doc(hidden)] pub format: RecordFormat,
    #[doc(hidden)] pub fps: f64,
    #[doc(hidden)] pub max_duration_s: f64,
    #[doc(hidden)] pub max_frames: u64,
    #[doc(hidden)] pub max_bytes: u64,
    #[doc(hidden)] pub seekable: bool,
}

/// Builds `ffmpeg` CLI arguments for raw RGBA frames piped on stdin.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn ffmpeg_args_for_recording(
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
#[doc(hidden)] pub enum RecordCapReason {
    MaxFrames,
    MaxDuration,
    MaxBytes,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl RecordCapReason {
    #[doc(hidden)] pub const fn as_str(self) -> &'static str {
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
#[doc(hidden)] pub struct RecordStopSummary {
    #[doc(hidden)] pub window: String,
    #[doc(hidden)] pub path: PathBuf,
    #[doc(hidden)] pub format: RecordFormat,
    #[doc(hidden)] pub width: u32,
    #[doc(hidden)] pub height: u32,
    #[doc(hidden)] pub fps: f64,
    #[doc(hidden)] pub frames: u64,
    #[doc(hidden)] pub repeated_frames: u64,
    #[doc(hidden)] pub dropped_frames: u64,
    #[doc(hidden)] pub bytes: u64,
    #[doc(hidden)] pub capped: bool,
    #[doc(hidden)] pub cap_reason: Option<RecordCapReason>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl RecordStopSummary {
    #[doc(hidden)] pub fn to_json(&self) -> Value {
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
#[doc(hidden)] pub fn fit_rgba_frame_into(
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

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn fit_rgba_frame(
    src: &[u8],
    src_size: (u32, u32),
    dst_size: (u32, u32),
) -> Vec<u8> {
    let mut out = Vec::new();
    fit_rgba_frame_into(src, src_size, dst_size, &mut out);
    out
}
