//! Video container, codec, quality, and `ffmpeg` argv construction for headless `--video`.

use std::path::Path;

use crate::image::{ColorGamut, ColorInfo, Matrix, Transfer};

/// The container and default codec `--video` picks from the file extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Container {
    /// H.264 or HEVC (`+faststart`): plays everywhere.
    Mp4,
    /// ProRes (4444 / 4444 XQ / 422 HQ) with alpha, or H.264 / HEVC, for editing.
    Mov,
    /// VP9 (8-bit or 10-bit Profile 2).
    Webm,
}

impl Container {
    pub(crate) fn of(path: &Path) -> Result<Container, String> {
        match path.extension().and_then(|e| e.to_str()) {
            Some(ext) if ext.eq_ignore_ascii_case("mp4") => Ok(Container::Mp4),
            Some(ext) if ext.eq_ignore_ascii_case("mov") => Ok(Container::Mov),
            Some(ext) if ext.eq_ignore_ascii_case("webm") => Ok(Container::Webm),
            _ => Err(format!("--video {}: use a .mp4, .mov or .webm file", path.display())),
        }
    }
}

/// Explicit video codec override passed via `--codec`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VideoCodec {
    /// H.264 (`libx264`).
    H264,
    /// HEVC / H.265 (`libx265`, Main 10 when source exceeds 8 bits, `-tag:v hvc1`).
    Hevc,
}

/// Apple ProRes profile override passed via `--prores` for `.mov` output.
#[cfg_attr(all(target_arch = "wasm32", not(feature = "tooling")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProResProfile {
    /// ProRes 422 HQ (`-profile:v hq`, `yuv422p10le`).
    Hq422,
    /// ProRes 4444 (`-profile:v 4444`, `yuva444p10le`, 10-bit + alpha).
    ProRes4444,
    /// ProRes 4444 XQ (`-profile:v 5`, highest-depth 4:4:4:4 + alpha).
    ProRes4444Xq,
}

/// Parses `--codec h264|hevc`.
#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
pub(crate) fn parse_video_codec(v: &str) -> Result<VideoCodec, String> {
    let s = v.trim();
    if s.eq_ignore_ascii_case("h264") {
        Ok(VideoCodec::H264)
    } else if s.eq_ignore_ascii_case("hevc") || s.eq_ignore_ascii_case("h265") {
        Ok(VideoCodec::Hevc)
    } else {
        Err(["--codec is h264 or hevc: ", v].concat())
    }
}

/// Parses `--prores 4444|4444xq|422hq`.
#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
pub(crate) fn parse_prores_profile(v: &str) -> Result<ProResProfile, String> {
    let s = v.trim();
    if s.eq_ignore_ascii_case("422hq") || s.eq_ignore_ascii_case("422-hq") {
        Ok(ProResProfile::Hq422)
    } else if s.eq_ignore_ascii_case("4444") {
        Ok(ProResProfile::ProRes4444)
    } else if s.eq_ignore_ascii_case("4444xq") || s.eq_ignore_ascii_case("4444-xq") {
        Ok(ProResProfile::ProRes4444Xq)
    } else {
        Err(["--prores is 4444, 4444xq or 422hq: ", v].concat())
    }
}

/// Parses `--crf N` as an integer in `0..=63` (codec-specific ceilings such as `51` for
/// H.264/HEVC are enforced in [`VideoConfig::validate_for`]).
#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
pub(crate) fn parse_crf(v: &str) -> Result<u8, String> {
    let s = v.trim();
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad_crf(v));
    }
    let n = s
        .parse::<u8>()
        .ok()
        .filter(|&n| n <= 63)
        .ok_or_else(|| bad_crf(v))?;
    Ok(n)
}

#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
#[cold]
#[inline(never)]
fn bad_crf(v: &str) -> String {
    ["--crf must be an integer in 0..=63: ", v].concat()
}

#[cold]
#[inline(never)]
fn crf_out_of_range(target: &str, max: u8, crf: u8) -> String {
    format!("--crf for {target} must be in 0..={max} (got {crf})")
}

#[cold]
#[inline(never)]
fn bad_bitrate(v: &str) -> String {
    ["--bitrate must be a positive rate such as 20M or 8000k: ", v].concat()
}

/// Parses and canonicalizes `--bitrate RATE` (`<number>[k|K|m|M|g|G]`, strictly positive and
/// finite) so invalid tokens or flag-injection payloads can never reach `ffmpeg`.
///
/// Lowercase `m` and `g` are normalized to `M` and `G` so `20m` means 20 Mbps rather than
/// `ffmpeg`'s SI milli-bit prefix; `K` is normalized to `k`.
pub(crate) fn parse_bitrate(v: &str) -> Result<String, String> {
    let s = v.trim();
    if s.is_empty() || s.len() > 32 || !s.is_ascii() {
        return Err(bad_bitrate(v));
    }
    let bytes = s.as_bytes();
    let (num, unit) = match *bytes.last().unwrap() {
        b'k' | b'K' => (&s[..s.len() - 1], Some('k')),
        b'm' | b'M' => (&s[..s.len() - 1], Some('M')),
        b'g' | b'G' => (&s[..s.len() - 1], Some('G')),
        _ => (s, None),
    };
    if num.is_empty()
        || num.starts_with('.')
        || num.ends_with('.')
        || num.bytes().filter(|&b| b == b'.').count() > 1
        || !num.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return Err(bad_bitrate(v));
    }
    if !num.parse::<f64>().is_ok_and(|n| n.is_finite() && n > 0.0) {
        return Err(bad_bitrate(v));
    }
    Ok(match unit {
        Some(u) => {
            // `u` is one ASCII byte (`k`, `M` or `G`).
            let mut rate = String::with_capacity(num.len() + 1);
            rate.push_str(num);
            rate.push(u);
            rate
        }
        None => num.to_owned(),
    })
}

/// Full configuration for headless `ffmpeg` video encoding.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct VideoConfig {
    pub(crate) seekable: bool,
    pub(crate) codec: Option<VideoCodec>,
    pub(crate) prores: Option<ProResProfile>,
    pub(crate) crf: Option<u8>,
    pub(crate) bitrate: Option<String>,
    /// When `true`, pipes 16-bit LE straight RGBA (`rgba64le`) instead of 8-bit `rgba`, enabling
    /// HEVC Main 10 (`yuv420p10le`), ProRes 4444 XQ default on `.mov`, and VP9 10-bit Profile 2.
    pub(crate) high_depth: bool,
    /// Output color metadata describing the encoded video stream.
    pub(crate) color: ColorInfo,
}

impl VideoConfig {
    pub(crate) fn from_args(
        args: &crate::tooling::Args,
        high_depth: bool,
        color: ColorInfo,
    ) -> Self {
        Self {
            seekable: args.seekable,
            codec: args.video_codec,
            prores: args.prores,
            crf: args.crf,
            bitrate: args.bitrate.clone(),
            high_depth,
            color,
        }
    }

    #[inline]
    pub(crate) fn is_hdr(&self) -> bool {
        matches!(self.color.transfer, Transfer::Pq | Transfer::Hlg)
    }

    #[inline]
    pub(crate) fn pipes_high_depth(&self) -> bool {
        self.high_depth || self.is_hdr()
    }

    /// Validates codec, profile, CRF, and bitrate compatibility with `container` before spawning
    /// `ffmpeg` (or initializing GPU resources).
    pub(crate) fn validate_for(&self, container: Container) -> Result<(), String> {
        if self.crf.is_some() && self.bitrate.is_some() {
            return Err("--crf cannot be combined with --bitrate".into());
        }
        if self.codec.is_some() && self.prores.is_some() {
            return Err("--codec cannot be combined with --prores".into());
        }
        if let Some(rate) = &self.bitrate {
            parse_bitrate(rate)?;
        }
        match container {
            Container::Mp4 => {
                if self.prores.is_some() {
                    return Err("--prores requires a .mov output file".into());
                }
                if let Some(crf) = self.crf && crf > 51 {
                    return Err(crf_out_of_range(".mp4", 51, crf));
                }
            }
            Container::Mov => {
                if self.codec.is_some() {
                    if let Some(crf) = self.crf && crf > 51 {
                        return Err(crf_out_of_range("H.264/HEVC", 51, crf));
                    }
                } else {
                    if self.crf.is_some() {
                        return Err(
                            "--crf is not supported for ProRes .mov; use --prores 422hq|4444|4444xq or --codec h264|hevc"
                                .into(),
                        );
                    }
                    if self.bitrate.is_some() {
                        return Err(
                            "--bitrate is not supported for ProRes .mov; use --prores 422hq|4444|4444xq or --codec h264|hevc"
                                .into(),
                        );
                    }
                }
            }
            Container::Webm => {
                if self.codec.is_some() {
                    return Err("--codec h264|hevc is not supported for .webm (VP9 only)".into());
                }
                if self.prores.is_some() {
                    return Err("--prores requires a .mov output file".into());
                }
                if let Some(crf) = self.crf && crf > 63 {
                    return Err(crf_out_of_range(".webm", 63, crf));
                }
            }
        }
        Ok(())
    }
}

fn color_flags(
    color: ColorInfo,
) -> (&'static str, &'static str, &'static str, &'static str, Option<&'static str>) {
    let is_hdr = matches!(color.transfer, Transfer::Pq | Transfer::Hlg);
    let (scale_matrix, colorspace) = match color.matrix {
        Matrix::Bt2020 => ("bt2020", "bt2020nc"),
        Matrix::Bt601 => ("bt601", "smpte170m"),
        Matrix::Bt709 => ("bt709", "bt709"),
    };
    let primaries = match color.gamut {
        ColorGamut::Bt2020 => "bt2020",
        ColorGamut::DisplayP3 => "smpte432",
        _ => "bt709",
    };
    let trc = match color.transfer {
        Transfer::Pq => "smpte2084",
        Transfer::Hlg => "arib-std-b67",
        Transfer::Srgb | Transfer::Bt709 | Transfer::Linear => "bt709",
    };
    let range = is_hdr.then_some("tv");
    (scale_matrix, colorspace, primaries, trc, range)
}

/// Builds the `setparams` video filter that stamps per-frame color properties onto converted YUV
/// frames.
///
/// In `ffmpeg` 9+, frame-level color properties emitted by `-vf` override output-side
/// `-color_primaries` / `-color_trc` flags; `rawvideo` stdin leaves them unspecified, so stamping
/// them explicitly keeps SDR and HDR tags intact across both current and older `ffmpeg` releases.
fn setparams_filter(colorspace: &str, primaries: &str, trc: &str) -> String {
    format!("setparams=range=tv:color_primaries={primaries}:color_trc={trc}:colorspace={colorspace}")
}

fn push_color_tags(
    args: &mut Vec<String>,
    colorspace: &str,
    primaries: &str,
    trc: &str,
    range: Option<&str>,
) {
    if let Some(range) = range {
        args.extend([
            "-color_primaries",
            primaries,
            "-color_trc",
            trc,
            "-colorspace",
            colorspace,
            "-color_range",
            range,
        ].map(String::from));
    } else {
        args.extend([
            "-colorspace",
            colorspace,
            "-color_primaries",
            primaries,
            "-color_trc",
            trc,
        ].map(String::from));
    }
}

/// The `ffmpeg` arguments for default 8-bit SDR raw RGBA frames on stdin.
pub(crate) fn ffmpeg_args(
    path: &Path,
    size: (u32, u32),
    fps: f64,
    seekable: bool,
) -> Result<Vec<String>, String> {
    ffmpeg_args_with(path, size, fps, &VideoConfig { seekable, ..VideoConfig::default() })
}

/// The `ffmpeg` arguments for raw RGBA (`rgba` or `rgba64le`) frames on stdin using `config`.
///
/// Arguments are returned as an argv vector for direct `Command::args` invocation (never a shell
/// command string). Frame-level `setparams` color tags are paired with output-side color flags so
/// both `ffmpeg` 9+ and older releases preserve primaries, transfer, matrix, and range metadata.
pub(crate) fn ffmpeg_args_with(
    path: &Path,
    size: (u32, u32),
    fps: f64,
    config: &VideoConfig,
) -> Result<Vec<String>, String> {
    let container = Container::of(path)?;
    config.validate_for(container)?;
    let high_depth = config.pipes_high_depth();
    let pix_fmt_in = if high_depth { "rgba64le" } else { "rgba" };
    let (scale_matrix, colorspace, primaries, trc, color_range) = color_flags(config.color);
    let bitrate = config.bitrate.as_deref().map(parse_bitrate).transpose()?;

    let mut args: Vec<String> = [
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-y",
        "-f",
        "rawvideo",
        "-pix_fmt",
        pix_fmt_in,
        "-s",
        &format!("{}x{}", size.0, size.1),
        "-r",
        &fps.to_string(),
        "-i",
        "-",
    ]
    .map(String::from)
    .into();

    match container {
        Container::Mp4 => {
            let codec = config.codec.unwrap_or(if config.is_hdr() {
                VideoCodec::Hevc
            } else {
                VideoCodec::H264
            });
            push_h264_or_hevc(
                &mut args,
                codec,
                config.seekable,
                config.crf,
                bitrate.as_deref(),
                high_depth,
                scale_matrix,
                colorspace,
                primaries,
                trc,
                color_range,
            );
        }
        Container::Mov => {
            if let Some(codec) = config.codec {
                push_h264_or_hevc(
                    &mut args,
                    codec,
                    config.seekable,
                    config.crf,
                    bitrate.as_deref(),
                    high_depth,
                    scale_matrix,
                    colorspace,
                    primaries,
                    trc,
                    color_range,
                );
            } else {
                let profile = config.prores.unwrap_or(if high_depth {
                    ProResProfile::ProRes4444Xq
                } else {
                    ProResProfile::ProRes4444
                });
                args.extend(["-c:v", "prores_ks"].map(String::from));
                match profile {
                    ProResProfile::Hq422 => {
                        args.extend(["-profile:v", "hq", "-pix_fmt", "yuv422p10le"].map(String::from));
                    }
                    ProResProfile::ProRes4444 => {
                        args.extend(["-profile:v", "4444", "-pix_fmt", "yuva444p10le"].map(String::from));
                    }
                    ProResProfile::ProRes4444Xq => {
                        args.extend(["-profile:v", "5"].map(String::from));
                    }
                }
                let setparams = setparams_filter(colorspace, primaries, trc);
                args.extend([
                    "-vf".to_owned(),
                    format!("scale=out_color_matrix={scale_matrix}:out_range=tv,{setparams}"),
                ]);
                args.extend(["-vendor", "apl0"].map(String::from));
                push_color_tags(&mut args, colorspace, primaries, trc, color_range);
            }
        }
        Container::Webm => {
            args.extend(["-c:v", "libvpx-vp9"].map(String::from));
            if high_depth {
                args.extend(["-profile:v", "2"].map(String::from));
            }
            if let Some(rate) = bitrate.as_deref() {
                args.extend(["-b:v", rate].map(String::from));
            } else {
                let crf = config.crf.unwrap_or(30);
                args.extend(["-crf".to_owned(), crf.to_string(), "-b:v".to_owned(), "0".to_owned()]);
            }
            let out_pix = if high_depth { "yuv420p10le" } else { "yuv420p" };
            let setparams = setparams_filter(colorspace, primaries, trc);
            args.extend([
                "-row-mt".to_owned(),
                "1".to_owned(),
                "-deadline".to_owned(),
                "good".to_owned(),
                "-cpu-used".to_owned(),
                "4".to_owned(),
                "-vf".to_owned(),
                format!(
                    "pad=ceil(iw/2)*2:ceil(ih/2)*2,scale=out_color_matrix={scale_matrix}:out_range=tv,format={out_pix},{setparams}"
                ),
            ]);
            push_color_tags(&mut args, colorspace, primaries, trc, color_range);
            if config.seekable {
                args.extend(["-g", "1"].map(String::from));
            }
        }
    }

    args.push(crate::tooling::inspect_socket::recording::ffmpeg_local_output_arg(path));
    Ok(args)
}

#[allow(clippy::too_many_arguments)]
fn push_h264_or_hevc(
    args: &mut Vec<String>,
    codec: VideoCodec,
    seekable: bool,
    crf: Option<u8>,
    bitrate: Option<&str>,
    high_depth: bool,
    scale_matrix: &str,
    colorspace: &str,
    primaries: &str,
    trc: &str,
    color_range: Option<&str>,
) {
    let preset = if seekable { "slow" } else { "medium" };
    let setparams = setparams_filter(colorspace, primaries, trc);
    match codec {
        VideoCodec::H264 => {
            args.extend(["-c:v", "libx264", "-preset", preset].map(String::from));
            if let Some(rate) = bitrate {
                args.extend(["-b:v", rate].map(String::from));
            } else {
                let q = crf.unwrap_or(if seekable { 22 } else { 18 });
                args.extend(["-crf".to_owned(), q.to_string()]);
            }
            if seekable {
                args.extend([
                    "-g", "1", "-keyint_min", "1", "-sc_threshold", "0", "-map_metadata", "-1",
                ].map(String::from));
            }
            args.extend([
                "-vf".to_owned(),
                format!(
                    "pad=ceil(iw/2)*2:ceil(ih/2)*2,scale=out_color_matrix={scale_matrix}:out_range=tv,format=yuv420p,{setparams}"
                ),
            ]);
            push_color_tags(args, colorspace, primaries, trc, color_range);
            args.extend(["-movflags", "+faststart"].map(String::from));
        }
        VideoCodec::Hevc => {
            args.extend(["-c:v", "libx265", "-preset", preset].map(String::from));
            if high_depth {
                args.extend(["-profile:v", "main10"].map(String::from));
            }
            if let Some(rate) = bitrate {
                args.extend(["-b:v", rate].map(String::from));
            } else {
                let q = crf.unwrap_or(if seekable { 22 } else { 18 });
                args.extend(["-crf".to_owned(), q.to_string()]);
            }
            if seekable {
                args.extend(["-g", "1", "-keyint_min", "1", "-map_metadata", "-1"].map(String::from));
            }
            let out_pix = if high_depth { "yuv420p10le" } else { "yuv420p" };
            args.extend([
                "-vf".to_owned(),
                format!(
                    "pad=ceil(iw/2)*2:ceil(ih/2)*2,scale=out_color_matrix={scale_matrix}:out_range=tv,format={out_pix},{setparams}"
                ),
                "-tag:v".to_owned(),
                "hvc1".to_owned(),
            ]);
            push_color_tags(args, colorspace, primaries, trc, color_range);
            args.extend(["-movflags", "+faststart"].map(String::from));
        }
    }
}