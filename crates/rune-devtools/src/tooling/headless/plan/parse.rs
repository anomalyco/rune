//! JSON parsing, validation, and CLI default inheritance for headless `--plan FILE.json|-`.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use rune_json::Value;

use crate::tooling::script::{MAX_SCRIPT_SECS, parse_prefer_event, parse_text_scale_event};
use crate::tooling::{Args, PreferPrefs, parse_prefer, parse_size, parse_stage};

/// Upper bound on per-shot `fps` so malformed JSON cannot trigger unbounded frame loops.
#[doc(hidden)] pub const MAX_PLAN_FPS: f64 = 10_000.0;
/// Upper bound on stepped frames per shot (`at * fps`).
#[doc(hidden)] pub const MAX_PLAN_FRAMES: f64 = 1_000_000.0;

/// Explicit crop override for one `--plan` shot.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum PlanCrop {
    /// Element key or path (resolved on the stage unless `whole_window` is true).
    Key(String),
    /// Logical-point `[x, y, w, h]` rectangle (relative to the stage unless `whole_window` is true).
    Rect([f32; 4]),
}

/// Explicit window or stage sizing override for one `--plan` shot.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum ShotSizing {
    Default,
    Window((f32, f32)),
    Stage((f32, f32)),
}

/// One validated shot entry parsed from a `--plan` JSON document (before CLI inheritance).
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct RawPlanShot {
    #[doc(hidden)] pub index: usize,
    #[doc(hidden)] pub story: String,
    #[doc(hidden)] pub out: PathBuf,
    #[doc(hidden)] pub variant: Option<String>,
    #[doc(hidden)] pub sizing: ShotSizing,
    #[doc(hidden)] pub dark: Option<bool>,
    #[doc(hidden)] pub prefer: PreferPrefs,
    #[doc(hidden)] pub text_scale: Option<f32>,
    #[doc(hidden)] pub at: Option<f64>,
    #[doc(hidden)] pub crop: Option<PlanCrop>,
    #[doc(hidden)] pub scale: Option<f32>,
    #[doc(hidden)] pub whole_window: Option<bool>,
    #[doc(hidden)] pub settle: Option<bool>,
    #[doc(hidden)] pub fps: Option<f64>,
}

/// Baseline accessibility and timing defaults captured once from CLI flags and `RUNE_*` presets.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct BaselineDefaults {
    #[doc(hidden)] pub size: (f32, f32),
    #[doc(hidden)] pub stage: Option<(f32, f32)>,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub dark: bool,
    #[doc(hidden)] pub reduce_motion: bool,
    #[doc(hidden)] pub reduce_transparency: bool,
    #[doc(hidden)] pub increase_contrast: bool,
    #[doc(hidden)] pub text_scale: f32,
    #[doc(hidden)] pub at: f64,
    #[doc(hidden)] pub fps: f64,
    #[doc(hidden)] pub whole_window: bool,
    #[doc(hidden)] pub settle: bool,
    #[doc(hidden)] pub time_scale: f32,
}

/// Effective per-shot configuration after applying CLI and runtime baseline defaults.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct ResolvedShot {
    #[doc(hidden)] pub index: usize,
    #[doc(hidden)] pub story: String,
    #[doc(hidden)] pub out: PathBuf,
    #[doc(hidden)] pub variant: Option<String>,
    #[doc(hidden)] pub sizing: ShotSizing,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub dark: bool,
    #[doc(hidden)] pub reduce_motion: bool,
    #[doc(hidden)] pub reduce_transparency: bool,
    #[doc(hidden)] pub increase_contrast: bool,
    #[doc(hidden)] pub text_scale: f32,
    #[doc(hidden)] pub at: f64,
    #[doc(hidden)] pub fps: f64,
    #[doc(hidden)] pub target_frame: usize,
    #[doc(hidden)] pub crop: Option<PlanCrop>,
    #[doc(hidden)] pub whole_window: bool,
    #[doc(hidden)] pub settle: bool,
}

/// Reads the raw JSON text for `--plan FILE.json|-` (`-` reads stdin).
#[doc(hidden)] pub fn read_plan_source(path: &Path) -> Result<String, String> {
    if path == Path::new("-") {
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf).map_err(|e| format!("--plan -: {e}"))?;
        Ok(buf)
    } else {
        std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// Parses and validates a `--plan` JSON array into raw shots (expanding paired `at`/`out` arrays
/// sorted stably by `at` so multi-time captures step strictly forward on one staged story).
#[doc(hidden)] pub fn parse_plan_json(raw: &str) -> Result<Vec<RawPlanShot>, String> {
    let doc: Value = rune_json::parse_owned(raw).map_err(|e| format!("invalid --plan JSON: {e}"))?;
    let Some(items) = doc.as_array() else {
        return Err("--plan JSON must be a non-empty array of shot objects".into());
    };
    if items.is_empty() {
        return Err("--plan JSON must contain at least one shot".into());
    }
    let mut shots = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        parse_shot_object(idx, item, &mut shots)?;
    }
    Ok(shots)
}

fn parse_shot_object(idx: usize, item: &Value, out: &mut Vec<RawPlanShot>) -> Result<(), String> {
    let Some(obj) = item.as_object() else {
        return Err(shot_err(idx, "expected a JSON object"));
    };
    for (key, _) in obj {
        if !matches!(
            key.as_str(),
            "story" | "out" | "variant" | "size" | "stage" | "theme" | "prefer"
                | "text_scale" | "at" | "crop" | "scale" | "whole_window" | "settle" | "fps"
        ) {
            return Err(shot_err_fmt(idx, format_args!("unknown field {key:?}")));
        }
    }
    let story = parse_non_empty_string(idx, "story", item.get("story"))?;
    let variant = opt_field(item, "variant").map(|v| parse_variant(idx, v)).transpose()?;
    let size = opt_field(item, "size").map(|v| parse_dims(idx, "size", v)).transpose()?;
    let stage = opt_field(item, "stage").map(|v| parse_dims(idx, "stage", v)).transpose()?;
    let sizing = match (size, stage) {
        (Some(_), Some(_)) => return Err(shot_err(idx, "\"stage\" conflicts with \"size\"")),
        (Some(s), None) => ShotSizing::Window(s),
        (None, Some(st)) => ShotSizing::Stage(st),
        (None, None) => ShotSizing::Default,
    };
    let dark = opt_field(item, "theme").map(|v| parse_theme(idx, v)).transpose()?;
    let prefer = opt_field(item, "prefer").map(|v| parse_prefer_json(idx, v)).transpose()?.unwrap_or_default();
    let text_scale = opt_field(item, "text_scale")
        .map(|v| parse_text_scale_event(v).map_err(|e| shot_err(idx, &e)))
        .transpose()?;
    let crop = opt_field(item, "crop").map(|v| parse_crop(idx, v)).transpose()?;
    let scale = opt_field(item, "scale").map(|v| parse_positive_f32(idx, "scale", v)).transpose()?;
    let whole_window = opt_field(item, "whole_window").map(|v| parse_bool(idx, "whole_window", v)).transpose()?;
    let settle = opt_field(item, "settle").map(|v| parse_bool(idx, "settle", v)).transpose()?;
    let fps = opt_field(item, "fps").map(|v| parse_fps(idx, v)).transpose()?;

    let raw_out = item
        .get("out")
        .filter(|v| !v.is_null())
        .ok_or_else(|| shot_err(idx, "missing required field \"out\""))?;
    let raw_at = opt_field(item, "at");
    let make = |at, path| RawPlanShot {
        index: idx,
        story: story.clone(),
        out: path,
        variant: variant.clone(),
        sizing,
        dark,
        prefer,
        text_scale,
        at,
        crop: crop.clone(),
        scale,
        whole_window,
        settle,
        fps,
    };
    match (raw_at, raw_out) {
        (Some(Value::Array(times)), Value::Array(paths)) => {
            if times.is_empty() {
                return Err(shot_err(idx, "\"at\" array must not be empty"));
            }
            if times.len() != paths.len() {
                return Err(shot_err_fmt(
                    idx,
                    format_args!(
                        "\"at\" array length ({}) must match \"out\" array length ({})",
                        times.len(),
                        paths.len()
                    ),
                ));
            }
            let mut pairs = Vec::with_capacity(times.len());
            for (j, (t, p)) in times.iter().zip(paths).enumerate() {
                let secs = parse_at_secs(idx, t).map_err(|e| format!("{e} (at[{j}])"))?;
                let path = parse_out_path(idx, p).map_err(|e| format!("{e} (out[{j}])"))?;
                pairs.push((secs, path));
            }
            // IEEE-754 total-order key matching `f64::total_cmp` (same mapping as `f32_sort_key`).
            rune_core::sort::sort_by_u64_key_stable(&mut pairs, |pair| {
                let bits = pair.0.to_bits();
                let mask = if bits & (1u64 << 63) != 0 {
                    u64::MAX
                } else {
                    1u64 << 63
                };
                bits ^ mask
            });
            out.reserve(pairs.len());
            for (secs, path) in pairs {
                out.push(make(Some(secs), path));
            }
        }
        (Some(Value::Array(_)), _) => {
            return Err(shot_err(idx, "when \"at\" is an array, \"out\" must be an array of the same length"));
        }
        (_, Value::Array(_)) => {
            return Err(shot_err(idx, "\"out\" array requires a matching \"at\" array of the same length"));
        }
        (at_val, path_val) => {
            let at = at_val.map(|v| parse_at_secs(idx, v)).transpose()?;
            let path = parse_out_path(idx, path_val)?;
            out.push(make(at, path));
        }
    }
    Ok(())
}

/// `shot #idx: detail`, built out of line: only a rejected plan pays for it.
#[cold]
#[inline(never)]
fn shot_err(idx: usize, detail: &str) -> String {
    format!("shot #{idx}: {detail}")
}

/// [`shot_err`] for a detail with formatted fields.
#[cold]
#[inline(never)]
fn shot_err_fmt(idx: usize, detail: std::fmt::Arguments<'_>) -> String {
    format!("shot #{idx}: {detail}")
}

fn opt_field<'a>(obj: &'a Value, key: &str) -> Option<&'a Value> {
    obj.get(key).filter(|v| !v.is_null())
}

fn parse_non_empty_string(idx: usize, field: &str, val: Option<&Value>) -> Result<String, String> {
    let Some(s) = val.and_then(Value::as_str) else {
        return Err(shot_err_fmt(idx, format_args!("\"{field}\" must be a non-empty string")));
    };
    if s.trim().is_empty() {
        return Err(shot_err_fmt(idx, format_args!("\"{field}\" must not be empty")));
    }
    Ok(s.to_owned())
}

fn parse_out_path(idx: usize, val: &Value) -> Result<PathBuf, String> {
    let Some(s) = val.as_str() else {
        return Err(shot_err(idx, "\"out\" must be a non-empty path string"));
    };
    if s.trim().is_empty() || s.contains('\0') {
        return Err(shot_err(idx, "\"out\" must be a non-empty path without NUL bytes"));
    }
    Ok(PathBuf::from(s))
}

fn parse_variant(idx: usize, val: &Value) -> Result<String, String> {
    if let Some(s) = val.as_str() {
        if s.trim().is_empty() {
            return Err(shot_err(idx, "\"variant\" must not be empty"));
        }
        return Ok(s.to_owned());
    }
    if let Some(n) = val.as_u64() && n >= 1 {
        return Ok(n.to_string());
    }
    Err(shot_err(idx, "\"variant\" must be a non-empty string or positive integer (>= 1)"))
}

fn parse_dims(idx: usize, field: &str, val: &Value) -> Result<(f32, f32), String> {
    if let Some(s) = val.as_str() {
        let parsed = if field == "stage" { parse_stage(s) } else { parse_size(s) };
        return parsed.map_err(|e| shot_err(idx, &e));
    }
    if let Some(items) = val.as_array() && items.len() == 2 {
        let w = parse_positive_f32(idx, field, &items[0])?;
        let h = parse_positive_f32(idx, field, &items[1])?;
        return Ok((w, h));
    }
    Err(shot_err_fmt(idx, format_args!("\"{field}\" must be \"WxH\" or [width, height], both finite numbers above 0")))
}

fn parse_positive_f32(idx: usize, field: &str, val: &Value) -> Result<f32, String> {
    let Some(raw) = val.as_f64().filter(|v| v.is_finite() && *v > 0.0) else {
        return Err(shot_err_fmt(idx, format_args!("\"{field}\" must be a finite number above 0")));
    };
    let v = raw as f32;
    if !v.is_finite() || v <= 0.0 {
        return Err(shot_err_fmt(idx, format_args!("\"{field}\" must be a finite f32 above 0: {raw}")));
    }
    Ok(v)
}

fn parse_theme(idx: usize, val: &Value) -> Result<bool, String> {
    match val.as_str() {
        Some("dark") => Ok(true),
        Some("light") => Ok(false),
        _ => Err(shot_err(idx, "\"theme\" must be \"dark\" or \"light\"")),
    }
}

fn parse_prefer_json(idx: usize, val: &Value) -> Result<PreferPrefs, String> {
    match val {
        Value::String(s) => parse_prefer(s).map_err(|e| shot_err(idx, &e)),
        Value::Array(items) => {
            let mut merged = PreferPrefs::default();
            for item in items {
                let Some(s) = item.as_str().filter(|s| !s.contains(',')) else {
                    return Err(shot_err(
                        idx,
                        "\"prefer\" array entries must be \"reduce-motion\", \"reduce-transparency\", or \"increase-contrast\"",
                    ));
                };
                let one = parse_prefer(s).map_err(|e| shot_err(idx, &e))?;
                merged = one.merge(merged);
            }
            Ok(merged)
        }
        Value::Object(_) => parse_prefer_event(val).map_err(|e| shot_err(idx, &e)),
        _ => Err(shot_err(
            idx,
            "\"prefer\" must be a comma-separated string, array of names, or boolean object",
        )),
    }
}

fn parse_at_secs(idx: usize, val: &Value) -> Result<f64, String> {
    val.as_f64()
        .filter(|v| v.is_finite() && (0.0..=MAX_SCRIPT_SECS).contains(v))
        .ok_or_else(|| shot_err_fmt(idx, format_args!("\"at\" must be a finite number between 0 and {MAX_SCRIPT_SECS}")))
}

fn parse_fps(idx: usize, val: &Value) -> Result<f64, String> {
    val.as_f64()
        .filter(|v| v.is_finite() && *v > 0.0 && *v <= MAX_PLAN_FPS)
        .ok_or_else(|| shot_err_fmt(idx, format_args!("\"fps\" must be a finite number in (0, {MAX_PLAN_FPS}]")))
}

fn parse_bool(idx: usize, field: &str, val: &Value) -> Result<bool, String> {
    val.as_bool().ok_or_else(|| shot_err_fmt(idx, format_args!("\"{field}\" must be a boolean")))
}

fn parse_crop_rect_f32(idx: usize, rect: [f64; 4]) -> Result<PlanCrop, String> {
    let mut out = [0.0f32; 4];
    for (i, raw) in rect.into_iter().enumerate() {
        let v = raw as f32;
        if !raw.is_finite() || !v.is_finite() {
            return Err(shot_err(idx, "\"crop\" rectangle values must be finite numbers"));
        }
        out[i] = v;
    }
    if out[0] < 0.0 || out[1] < 0.0 || out[2] <= 0.0 || out[3] <= 0.0 {
        return Err(shot_err(idx, "\"crop\" rectangle needs x >= 0, y >= 0, w > 0, h > 0"));
    }
    Ok(PlanCrop::Rect(out))
}

fn parse_crop(idx: usize, val: &Value) -> Result<PlanCrop, String> {
    if let Some(s) = val.as_str() {
        if s.trim().is_empty() {
            return Err(shot_err(idx, "\"crop\" must not be empty"));
        }
        if s.contains(',') {
            // Parsed into a fixed array, no `Vec`: every part must parse (first error wins, as
            // a collect would), then exactly 4 must be present.
            let mut rect = [0.0f64; 4];
            let mut count = 0usize;
            for part in s.split(',') {
                let v = part
                    .trim()
                    .parse::<f64>()
                    .map_err(|_| shot_err(idx, "\"crop\" must be a key/path or x,y,w,h in points"))?;
                if let Some(slot) = rect.get_mut(count) {
                    *slot = v;
                }
                count += 1;
            }
            if count != 4 {
                return Err(shot_err(idx, "\"crop\" rectangle must have 4 values (x,y,w,h)"));
            }
            return parse_crop_rect_f32(idx, rect);
        }
        return Ok(PlanCrop::Key(s.to_owned()));
    }
    if let Some(items) = val.as_array() && items.len() == 4 {
        let mut rect = [0.0f64; 4];
        for (i, item) in items.iter().enumerate() {
            rect[i] = item.as_f64().ok_or_else(|| shot_err(idx, "\"crop\" array must contain 4 numbers"))?;
        }
        return parse_crop_rect_f32(idx, rect);
    }
    Err(shot_err(idx, "\"crop\" must be a non-empty key/path string, \"x,y,w,h\", or [x, y, w, h]"))
}

/// Resolves raw plan shots against the CLI flags and runtime baseline defaults.
#[doc(hidden)] pub fn resolve_shots(
    raw: Vec<RawPlanShot>,
    args: &Args,
    base: BaselineDefaults,
) -> Result<Vec<ResolvedShot>, String> {
    if !base.at.is_finite() || !(0.0..=MAX_SCRIPT_SECS).contains(&base.at) {
        return Err(format!("--at must be between 0 and {MAX_SCRIPT_SECS} seconds"));
    }
    if !base.fps.is_finite() || base.fps <= 0.0 || base.fps > MAX_PLAN_FPS {
        return Err(format!("--fps must be a finite number in (0, {MAX_PLAN_FPS}]"));
    }
    let default_crop = args.crop_key.as_ref().map(|k| PlanCrop::Key(k.clone()));
    let mut resolved = Vec::with_capacity(raw.len());
    for shot in raw {
        let at = shot.at.unwrap_or(base.at);
        let fps = shot.fps.unwrap_or(base.fps);
        let frames_f = at * fps;
        if !frames_f.is_finite() || frames_f < 0.0 || frames_f > MAX_PLAN_FRAMES {
            return Err(shot_err_fmt(
                shot.index,
                format_args!("at ({at} s) * fps ({fps}) exceeds the {MAX_PLAN_FRAMES} frame limit"),
            ));
        }
        resolved.push(ResolvedShot {
            index: shot.index,
            story: shot.story,
            out: shot.out,
            variant: shot.variant,
            sizing: shot.sizing,
            scale: shot.scale.unwrap_or(base.scale),
            dark: shot.dark.unwrap_or(base.dark),
            reduce_motion: shot.prefer.reduce_motion.unwrap_or(base.reduce_motion),
            reduce_transparency: shot.prefer.reduce_transparency.unwrap_or(base.reduce_transparency),
            increase_contrast: shot.prefer.increase_contrast.unwrap_or(base.increase_contrast),
            text_scale: shot.text_scale.unwrap_or(base.text_scale),
            at,
            fps,
            target_frame: frames_f.round() as usize,
            crop: shot.crop.or_else(|| default_crop.clone()),
            whole_window: shot.whole_window.unwrap_or(base.whole_window),
            settle: shot.settle.unwrap_or(base.settle),
        });
    }
    Ok(resolved)
}

/// Ensures bare filenames (`"shot.png"`) carry an explicit `"."` parent so `create_dir_all` inside
/// [`crate::render::write_png`] succeeds across platforms while preserving nested directory creation.
#[doc(hidden)] pub fn normalize_out_path(path: &Path) -> PathBuf {
    if path.parent().is_some_and(|p| p.as_os_str().is_empty()) {
        Path::new(".").join(path)
    } else {
        path.to_path_buf()
    }
}
