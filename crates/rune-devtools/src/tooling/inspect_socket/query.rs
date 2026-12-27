//! Lightweight selector query (`find`) and additive v2 parameter parsers (`window.resize`,
//! `window.appearance`, `window.foreground`, `record.start`, `record.stop`, `quit`) for
//! `--inspect-socket`.

use std::time::Duration;

use rune_json::{Value, json};

use crate::runtime::RuntimeCore;
use crate::tooling::PreferPrefs;

use super::MAX_CLOCK_ADVANCE_S;
use super::protocol::{
    ClockMode, Method, WaitCondition, parse_optional_allow_keys, parse_optional_bool,
    parse_optional_timeout, parse_optional_window,
};
use super::recording::{
    DEFAULT_RECORD_FPS, DEFAULT_RECORD_MAX_BYTES, DEFAULT_RECORD_MAX_DURATION_S,
    MAX_RECORD_BYTES, MAX_RECORD_DURATION_S, MAX_RECORD_FPS, MAX_RECORD_FRAMES,
    MIN_RECORD_BYTES, MIN_RECORD_FPS, MIN_RECORD_MAX_DURATION_S, RecordConfig,
    validate_recording_path,
};

/// Default maximum candidate entries returned by `find`.
#[doc(hidden)] pub const DEFAULT_FIND_LIMIT: usize = 20;
/// Hard ceiling on candidate entries returned by `find`.
#[doc(hidden)] pub const MAX_FIND_LIMIT: usize = 100;
/// Maximum logical dimension accepted by `window.resize`.
#[doc(hidden)] pub const MAX_RESIZE_DIMENSION: f32 = 16_384.0;

/// Lightweight element selector evaluated against live non-exiting elements.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct FindQuery {
    /// Case-insensitive accessibility role match (e.g. `"button"`, `"text"`).
    #[doc(hidden)] pub role: Option<String>,
    /// Exact element key or `/`-separated path suffix match.
    #[doc(hidden)] pub key: Option<String>,
    /// Exact `El::test_id` match.
    #[doc(hidden)] pub test_id: Option<String>,
    /// Case-sensitive substring match on non-secure element `label`.
    #[doc(hidden)] pub label: Option<String>,
    /// Case-sensitive substring match on non-secure element `text`.
    #[doc(hidden)] pub text: Option<String>,
    /// Optional ancestor key or `/`-separated path suffix restricting the search subtree.
    #[doc(hidden)] pub within: Option<String>,
    /// Optional 0-based match index when disambiguating multiple matches.
    #[doc(hidden)] pub nth: Option<usize>,
    /// Maximum candidate entries returned in `candidates`.
    #[doc(hidden)] pub limit: usize,
}

impl FindQuery {
    #[doc(hidden)] pub fn has_predicate(&self) -> bool {
        self.role.is_some()
            || self.key.is_some()
            || self.test_id.is_some()
            || self.label.is_some()
            || self.text.is_some()
    }
}

/// Color scheme override requested by `window.appearance`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WindowAppearanceScheme {
    Light,
    Dark,
    System,
}

impl WindowAppearanceScheme {
    #[cfg_attr(any(target_arch = "wasm32", target_os = "android", not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
    #[doc(hidden)] pub const fn to_color_scheme(self) -> crate::ColorScheme {
        match self {
            Self::Light => crate::ColorScheme::Light,
            Self::Dark => crate::ColorScheme::Dark,
            Self::System => crate::ColorScheme::System,
        }
    }

}

/// Live appearance and accessibility preference patch requested by `window.appearance`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct AppearancePatch {
    #[doc(hidden)] pub scheme: Option<WindowAppearanceScheme>,
    #[doc(hidden)] pub prefer: PreferPrefs,
    #[doc(hidden)] pub text_scale: Option<f32>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Debug)]
#[doc(hidden)] pub struct FindMethod {
    #[doc(hidden)] pub window: Option<String>,
    #[doc(hidden)] pub query: FindQuery,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Debug)]
#[doc(hidden)] pub struct WaitMethod {
    #[doc(hidden)] pub window: Option<String>,
    #[doc(hidden)] pub condition: WaitCondition,
    #[doc(hidden)] pub timeout: Duration,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Debug)]
#[doc(hidden)] pub struct ClockMethod {
    #[doc(hidden)] pub window: Option<String>,
    #[doc(hidden)] pub mode: Option<ClockMode>,
    #[doc(hidden)] pub advance: Option<f64>,
    #[doc(hidden)] pub await_frame: bool,
    #[doc(hidden)] pub timeout: Duration,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Debug)]
#[doc(hidden)] pub struct WindowResizeMethod {
    #[doc(hidden)] pub window: Option<String>,
    #[doc(hidden)] pub width: f32,
    #[doc(hidden)] pub height: f32,
    #[doc(hidden)] pub await_frame: bool,
    #[doc(hidden)] pub timeout: Duration,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Debug)]
#[doc(hidden)] pub struct WindowAppearanceMethod {
    #[doc(hidden)] pub window: Option<String>,
    #[doc(hidden)] pub patch: AppearancePatch,
    #[doc(hidden)] pub await_frame: bool,
    #[doc(hidden)] pub timeout: Duration,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Debug)]
#[doc(hidden)] pub struct RecordStartMethod {
    #[doc(hidden)] pub window: Option<String>,
    #[doc(hidden)] pub config: RecordConfig,
}

impl AppearancePatch {
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.scheme.is_none()
            && self.prefer.reduce_motion.is_none()
            && self.prefer.reduce_transparency.is_none()
            && self.prefer.increase_contrast.is_none()
            && self.text_scale.is_none()
    }
}

/// `path` is `suffix` or ends in `/{suffix}`, checked without formatting a probe string.
fn path_matches_suffix(path: &str, suffix: &str) -> bool {
    path == suffix || path.strip_suffix(suffix).is_some_and(|head| head.ends_with('/'))
}

/// `path` is `ancestor` or starts with `{ancestor}/`, checked without formatting a probe string.
fn path_within_ancestor(path: &str, ancestor: &str) -> bool {
    path == ancestor || path.strip_prefix(ancestor).is_some_and(|tail| tail.starts_with('/'))
}

fn r2(v: f32) -> f64 {
    ((v as f64) * 100.0).round() / 100.0
}

/// Evaluates `query` against `rt`'s live non-exiting element tree without leaking secure fields.
#[cfg_attr(any(target_arch = "wasm32", target_os = "android", not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub fn eval_find(
    rt: &RuntimeCore,
    query: &FindQuery,
    window: &str,
    frame: u64,
) -> Value {
    let elements = rt.elements();
    let within_paths: Vec<&str> = match query.within.as_deref() {
        Some(within) => elements
            .iter()
            .filter(|el| !el.exiting)
            .filter(|el| {
                el.key.as_deref() == Some(within) || path_matches_suffix(&el.path, within)
            })
            .map(|el| el.path.as_str())
            .collect(),
        None => Vec::new(),
    };

    let mut matched_indices = Vec::new();
    for (idx, el) in elements.iter().enumerate() {
        if el.exiting {
            continue;
        }
        if query.within.is_some()
            && !within_paths.iter().any(|anc| path_within_ancestor(&el.path, anc))
        {
            continue;
        }
        if let Some(role) = query.role.as_deref()
            && !el.role.eq_ignore_ascii_case(role)
        {
            continue;
        }
        if let Some(key) = query.key.as_deref()
            && el.key.as_deref() != Some(key)
            && !path_matches_suffix(&el.path, key)
        {
            continue;
        }
        if let Some(tid) = query.test_id.as_deref()
            && el.test_id.as_deref() != Some(tid)
        {
            continue;
        }
        let secure = rt.element_is_secure(&el.path);
        if let Some(label) = query.label.as_deref()
            && (secure || !el.label.as_deref().is_some_and(|l| l.contains(label)))
        {
            continue;
        }
        if let Some(text) = query.text.as_deref()
            && (secure || !el.text.as_deref().is_some_and(|t| t.contains(text)))
        {
            continue;
        }
        matched_indices.push(idx);
    }

    let make_entry = |idx: usize| -> Value {
        let el = &elements[idx];
        let secure = rt.element_is_secure(&el.path);
        let mut entry = json!({
            "path": &el.path,
            "role": el.role,
            "rect": el.rect.map(r2),
            "focusable": el.focusable,
            "focused": el.focused,
            "inert": el.inert,
            "secure": secure,
        });
        if let Some(k) = &el.key {
            entry["key"] = k.clone().into();
        }
        if let Some(tid) = &el.test_id {
            entry["testId"] = tid.clone().into();
        }
        if !secure {
            if let Some(l) = &el.label {
                entry["label"] = l.clone().into();
            }
            if let Some(t) = &el.text {
                entry["text"] = t.clone().into();
            }
        }
        entry
    };

    let total = matched_indices.len();
    let limit = query.limit.clamp(1, MAX_FIND_LIMIT);
    let candidates: Vec<Value> = matched_indices
        .iter()
        .take(limit)
        .map(|&idx| make_entry(idx))
        .collect();

    let (chosen, ambiguous) = match query.nth {
        Some(nth) => (matched_indices.get(nth).map(|&idx| make_entry(idx)), false),
        None if total == 1 => (Some(make_entry(matched_indices[0])), false),
        None if total > 1 => (None, true),
        None => (None, false),
    };

    json!({
        "frame": frame,
        "revision": rt.commit_generation(),
        "window": window,
        "total": total,
        "matched": chosen.is_some(),
        "ambiguous": ambiguous,
        "match": chosen,
        "candidates": candidates,
    })
}

fn parse_optional_nonempty_str(
    params: &Value,
    field: &str,
    method: &str,
) -> Result<Option<String>, String> {
    match params.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.is_empty() && !s.contains('\0') => Ok(Some(s.clone())),
        Some(_) => Err(format!("{method} \"{field}\" must be a non-empty string without NUL bytes")),
    }
}

#[doc(hidden)] pub fn parse_find(mut params: Value) -> Result<Method, String> {
    let window = parse_optional_window(&mut params)?;
    let role = parse_optional_nonempty_str(&params, "role", "find")?;
    let key = parse_optional_nonempty_str(&params, "key", "find")?;
    let test_id = parse_optional_nonempty_str(&params, "testId", "find")?;
    let label = parse_optional_nonempty_str(&params, "label", "find")?;
    let text = parse_optional_nonempty_str(&params, "text", "find")?;
    let within = parse_optional_nonempty_str(&params, "within", "find")?;
    let nth = match params.get("nth") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| "find \"nth\" must be a non-negative integer".to_owned())?,
        ),
    };
    let limit = match params.get("limit") {
        None | Some(Value::Null) => DEFAULT_FIND_LIMIT,
        Some(v) => v
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| (1..=MAX_FIND_LIMIT).contains(&n))
            .ok_or_else(|| {
                format!("find \"limit\" must be an integer between 1 and {MAX_FIND_LIMIT}")
            })?,
    };
    let query = FindQuery {
        role,
        key,
        test_id,
        label,
        text,
        within,
        nth,
        limit,
    };
    if !query.has_predicate() {
        return Err(
            "find requires at least one selector: \"role\", \"key\", \"testId\", \"label\", or \"text\""
                .into(),
        );
    }
    Ok(Method::Find(Box::new(FindMethod { window, query })))
}

#[doc(hidden)] pub fn parse_window_resize(mut params: Value) -> Result<Method, String> {
    let window = parse_optional_window(&mut params)?;
    let await_frame = parse_optional_bool(&params, "awaitFrame", true)?;
    let timeout = parse_optional_timeout(&params)?;
    let parse_dim = |field: &str| -> Result<f32, String> {
        let raw = params
            .get(field)
            .and_then(Value::as_f64)
            .filter(|&n| n.is_finite() && (1.0..=f64::from(MAX_RESIZE_DIMENSION)).contains(&n))
            .ok_or_else(|| {
                format!(
                    "window.resize \"{field}\" must be a finite number between 1 and {MAX_RESIZE_DIMENSION}"
                )
            })?;
        Ok(raw as f32)
    };
    let width = parse_dim("width")?;
    let height = parse_dim("height")?;
    Ok(Method::WindowResize(Box::new(WindowResizeMethod {
        window,
        width,
        height,
        await_frame,
        timeout,
    })))
}

#[doc(hidden)] pub fn parse_window_appearance(mut params: Value) -> Result<Method, String> {
    let window = parse_optional_window(&mut params)?;
    let await_frame = parse_optional_bool(&params, "awaitFrame", true)?;
    let timeout = parse_optional_timeout(&params)?;
    let scheme = match params.get("scheme") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => match s.as_str() {
            "light" => Some(WindowAppearanceScheme::Light),
            "dark" => Some(WindowAppearanceScheme::Dark),
            "system" => Some(WindowAppearanceScheme::System),
            other => {
                return Err(format!(
                    "window.appearance \"scheme\" must be \"light\", \"dark\", or \"system\", got {other:?}"
                ));
            }
        },
        Some(_) => {
            return Err(
                "window.appearance \"scheme\" must be \"light\", \"dark\", or \"system\"".into(),
            );
        }
    };
    let opt_bool = |field: &str| -> Result<Option<bool>, String> {
        match params.get(field) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_bool()
                .map(Some)
                .ok_or_else(|| format!("window.appearance \"{field}\" must be a boolean")),
        }
    };
    let prefer = PreferPrefs {
        reduce_motion: opt_bool("reduceMotion")?,
        reduce_transparency: opt_bool("reduceTransparency")?,
        increase_contrast: opt_bool("increaseContrast")?,
    };
    let text_scale = match params.get("textScale") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let n = v
                .as_f64()
                .filter(|n| n.is_finite() && (0.25..=5.0).contains(n))
                .ok_or_else(|| {
                    "window.appearance \"textScale\" must be a finite number between 0.25 and 5.0"
                        .to_owned()
                })?;
            Some(n as f32)
        }
    };
    let patch = AppearancePatch {
        scheme,
        prefer,
        text_scale,
    };
    if patch.is_empty() {
        return Err(
            "window.appearance requires at least one of \"scheme\", \"reduceMotion\", \"reduceTransparency\", \"increaseContrast\", or \"textScale\""
                .into(),
        );
    }
    Ok(Method::WindowAppearance(Box::new(WindowAppearanceMethod {
        window,
        patch,
        await_frame,
        timeout,
    })))
}

#[doc(hidden)] pub fn parse_window_foreground(mut params: Value) -> Result<Method, String> {
    let window = parse_optional_window(&mut params)?;
    let confirm = parse_optional_bool(&params, "confirm", false)?;
    Ok(Method::WindowForeground { window, confirm })
}

#[doc(hidden)] pub fn parse_record_start(mut params: Value) -> Result<Method, String> {
    let window = parse_optional_window(&mut params)?;
    let raw_path = params
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "record.start requires a non-empty string \"path\"".to_owned())?;
    let (path, format) = validate_recording_path(raw_path)?;
    let fps = match params.get("fps") {
        None | Some(Value::Null) => DEFAULT_RECORD_FPS,
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite() && (MIN_RECORD_FPS..=MAX_RECORD_FPS).contains(n))
            .ok_or_else(|| {
                format!(
                    "record.start \"fps\" must be a finite number between {MIN_RECORD_FPS} and {MAX_RECORD_FPS}"
                )
            })?,
    };
    let max_duration_s = match params.get("maxDuration") {
        None | Some(Value::Null) => DEFAULT_RECORD_MAX_DURATION_S,
        Some(v) => v
            .as_f64()
            .filter(|n| {
                n.is_finite() && (MIN_RECORD_MAX_DURATION_S..=MAX_RECORD_DURATION_S).contains(n)
            })
            .ok_or_else(|| {
                format!(
                    "record.start \"maxDuration\" must be a finite number between {MIN_RECORD_MAX_DURATION_S} and {MAX_RECORD_DURATION_S} seconds"
                )
            })?,
    };
    let default_frames = ((max_duration_s * fps).ceil() as u64).clamp(1, MAX_RECORD_FRAMES);
    let max_frames = match params.get("maxFrames") {
        None | Some(Value::Null) => default_frames,
        Some(v) => v
            .as_u64()
            .filter(|&n| (1..=MAX_RECORD_FRAMES).contains(&n))
            .ok_or_else(|| {
                format!("record.start \"maxFrames\" must be an integer between 1 and {MAX_RECORD_FRAMES}")
            })?,
    };
    let max_bytes = match params.get("maxBytes") {
        None | Some(Value::Null) => DEFAULT_RECORD_MAX_BYTES,
        Some(v) => v
            .as_u64()
            .filter(|&n| (MIN_RECORD_BYTES..=MAX_RECORD_BYTES).contains(&n))
            .ok_or_else(|| {
                format!(
                    "record.start \"maxBytes\" must be an integer in {MIN_RECORD_BYTES}..={MAX_RECORD_BYTES}"
                )
            })?,
    };
    let seekable = parse_optional_bool(&params, "seekable", false)?;
    Ok(Method::RecordStart(Box::new(RecordStartMethod {
        window,
        config: RecordConfig {
            path,
            format,
            fps,
            max_duration_s,
            max_frames,
            max_bytes,
            seekable,
        },
    })))
}

#[doc(hidden)] pub fn parse_record_stop(mut params: Value) -> Result<Method, String> {
    let window = parse_optional_window(&mut params)?;
    Ok(Method::RecordStop { window })
}

#[doc(hidden)] pub fn parse_quit(params: Value) -> Result<Method, String> {
    let confirm = parse_optional_bool(&params, "confirm", false)?;
    Ok(Method::Quit { confirm })
}

#[doc(hidden)] pub fn parse_wait(mut params: Value) -> Result<Method, String> {
    let window = parse_optional_window(&mut params)?;
    let timeout = parse_optional_timeout(&params)?;
    let key = match params.get("key") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(_) => return Err("wait \"key\" must be a non-empty string".into()),
    };
    let text = match params.get("text") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(_) => return Err("wait \"text\" must be a non-empty string".into()),
    };
    let idle = parse_optional_bool(&params, "idle", false)?;
    let frame = match params.get("frame") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .ok_or_else(|| "wait \"frame\" must be a non-negative integer".to_owned())?,
        ),
    };
    let condition = WaitCondition { key, text, idle, frame };
    if condition.is_empty() {
        return Err("wait requires at least one condition: \"key\", \"text\", \"idle\": true, or \"frame\"".into());
    }
    Ok(Method::Wait(Box::new(WaitMethod {
        window,
        condition,
        timeout,
    })))
}

#[doc(hidden)] pub fn parse_clock(mut params: Value) -> Result<Method, String> {
    let window = parse_optional_window(&mut params)?;
    let await_frame = parse_optional_bool(&params, "awaitFrame", true)?;
    let timeout = parse_optional_timeout(&params)?;
    let mode = match params.get("mode") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => match s.as_str() {
            "wall" => Some(ClockMode::Wall),
            "virtual" => Some(ClockMode::Virtual),
            other => return Err(format!("clock \"mode\" must be \"wall\" or \"virtual\", got {other:?}")),
        },
        Some(_) => return Err("clock \"mode\" must be \"wall\" or \"virtual\"".into()),
    };
    let advance = match params.get("advance") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let dt = v
                .as_f64()
                .filter(|d| d.is_finite() && (0.0..=MAX_CLOCK_ADVANCE_S).contains(d))
                .ok_or_else(|| {
                    format!("clock \"advance\" must be a finite number between 0 and {MAX_CLOCK_ADVANCE_S} seconds")
                })?;
            Some(dt)
        }
    };
    if mode == Some(ClockMode::Wall) && advance.is_some() {
        return Err("clock cannot combine \"mode\": \"wall\" with \"advance\"".into());
    }
    Ok(Method::Clock(Box::new(ClockMethod {
        window,
        mode,
        advance,
        await_frame,
        timeout,
    })))
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Debug)]
#[doc(hidden)] pub struct A11yAuditMethod {
    #[doc(hidden)] pub window: Option<String>,
    #[doc(hidden)] pub options: crate::a11y::A11yAuditOptions,
}

fn parse_audit_rules(params: &Value, field: &str) -> Result<Vec<crate::a11y::A11yAuditRule>, String> {
    let Some(val) = params.get(field) else {
        return Ok(Vec::new());
    };
    if val.is_null() {
        return Ok(Vec::new());
    }
    let Some(arr) = val.as_array() else {
        return Err(format!("a11y.audit \"{field}\" must be an array of rule names"));
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(format!("a11y.audit \"{field}\" entries must be rule name strings"));
        };
        let rule = crate::a11y::A11yAuditRule::parse(s).ok_or_else(|| {
            format!("a11y.audit unknown rule {s:?} in \"{field}\"")
        })?;
        out.push(rule);
    }
    Ok(out)
}

#[doc(hidden)] pub fn parse_a11y_audit(mut params: Value) -> Result<Method, String> {
    let window = parse_optional_window(&mut params)?;
    let mut options = crate::a11y::A11yAuditOptions::new();
    if parse_optional_bool(&params, "contrast", false)? {
        options = options.with_contrast(true);
    }
    if let Some(v) = params.get("minTargetSize")
        && !v.is_null()
    {
        let pt = v
            .as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0 && *n <= f64::from(MAX_RESIZE_DIMENSION))
            .ok_or_else(|| {
                "a11y.audit \"minTargetSize\" must be a finite non-negative number".to_owned()
            })?;
        options = options.min_target_size(pt as f32);
    }
    for rule in parse_audit_rules(&params, "enable")? {
        options = options.enable(rule);
    }
    for rule in parse_audit_rules(&params, "disable")? {
        options = options.disable(rule);
    }
    for key in parse_optional_allow_keys(&params)? {
        options = options.allow_key(key);
    }
    Ok(Method::A11yAudit(Box::new(A11yAuditMethod { window, options })))
}

/// Evaluates `a11y.audit` against `rt`, redacting `detail` on secure nodes under
/// `PrivacyPolicy::Strict`.
#[cfg_attr(
    any(
        target_arch = "wasm32",
        not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))
    ),
    allow(dead_code)
)]
#[doc(hidden)] pub fn eval_a11y_audit(
    rt: &RuntimeCore,
    options: &crate::a11y::A11yAuditOptions,
    window: &str,
    frame: u64,
    idle: bool,
) -> Value {
    let revision = rt.commit_generation();
    let issues = rt.a11y_audit_redacted(options, true);
    let items: Vec<Value> = issues
        .into_iter()
        .map(|issue| {
            let location = issue.location.map_or(Value::Null, |loc| {
                json!({
                    "file": loc.file,
                    "line": loc.line,
                    "column": loc.column,
                })
            });
            json!({
                "key": issue.key,
                "role": issue.role,
                "rule": issue.rule.as_str(),
                "detail": issue.detail,
                "location": location,
            })
        })
        .collect();
    json!({
        "frame": frame,
        "revision": revision,
        "window": window,
        "idle": idle,
        "count": items.len(),
        "issues": items,
    })
}
