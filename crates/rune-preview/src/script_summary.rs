#![forbid(unsafe_code)]

//! Bounded summarization of Rune `--script` JSON documents into declared [`ActionStep`] metadata.

use serde_json::Value;

use super::manifest::{ActionStep, MAX_ACTIONS, MAX_MANIFEST_BYTES, MAX_TEXT_FIELD_BYTES};

/// Parses a Rune `--script` JSON document (`[...]` or `{"events": [...]}`) into bounded
/// human-readable [`ActionStep`] summaries recorded as declared scenario metadata.
///
/// Aligns with `tooling/script.rs`: `"key"` identifies a target element and defaults its action
/// kind to `"tap"` when `"type"` / `"kind"` is absent, whereas keyboard events specify
/// `{"type": "key", "name": "..."}`.
pub fn parse_action_script_json(raw: &str) -> Result<Vec<ActionStep>, String> {
    if raw.len() > MAX_MANIFEST_BYTES {
        return Err(invalid(format_args!(
            "script JSON size {} exceeds maximum {MAX_MANIFEST_BYTES}",
            raw.len()
        )));
    }
    let parsed: Value = serde_json::from_str(raw)
        .map_err(|e| invalid(format_args!("invalid action script JSON: {e}")))?;
    let items = match &parsed {
        Value::Array(arr) => arr,
        Value::Object(map) => map
            .get("events")
            .and_then(Value::as_array)
            .ok_or_else(|| "script JSON object must contain an \"events\" array".to_owned())?,
        _ => {
            return Err("script JSON must be an array of events or {\"events\": [...]}".to_owned());
        }
    };
    if items.len() > MAX_ACTIONS {
        return Err(invalid(format_args!(
            "script contains {} events, exceeding maximum {MAX_ACTIONS}",
            items.len()
        )));
    }

    let mut steps = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| invalid(format_args!("script event [{index}] must be a JSON object")))?;
        let t_secs = match obj.get("t") {
            None | Some(Value::Null) => 0.0,
            Some(v) => v
                .as_f64()
                .ok_or_else(|| invalid(format_args!("script event [{index}] \"t\" must be a number")))?,
        };
        if !(t_secs.is_finite() && (0.0..=86_400.0).contains(&t_secs)) {
            return Err(invalid(format_args!(
                "script event [{index}] \"t\" must be in 0..=86400 seconds; got {t_secs}"
            )));
        }
        let target = ["target", "key", "focus_key", "path", "selector", "window"]
            .into_iter()
            .find_map(|k| obj.get(k).and_then(Value::as_str))
            .map(bound_field);
        let detail = summarize_action_detail(obj).map(bound_owned);
        steps.push(ActionStep {
            index,
            t_secs,
            kind: bound_field(infer_action_kind(obj)),
            target,
            detail,
        });
    }
    Ok(steps)
}

/// Borrowed from the event or a static name; [`bound_field`] makes the one owned copy.
fn infer_action_kind(obj: &serde_json::Map<String, Value>) -> &str {
    for key in ["type", "kind", "action", "event"] {
        if let Some(val) = obj.get(key).and_then(Value::as_str)
            && !val.trim().is_empty()
        {
            return val.trim();
        }
    }
    let known = "mark click press release move drag scroll wheel text paste resize prefer wait \
                 trigger focus_key shortcut physical modifier hold menu power open_url";
    if let Some(known) = known.split(' ').find(|k| obj.contains_key(*k)) {
        return known;
    }
    if obj.contains_key("focus") {
        return "focus";
    }
    if obj.contains_key("key") || (obj.contains_key("x") && obj.contains_key("y")) {
        return "tap";
    }
    if obj.contains_key("window") {
        return "window";
    }
    "tap"
}

fn summarize_action_detail(obj: &serde_json::Map<String, Value>) -> Option<String> {
    if let Some(mark) = obj.get("mark").and_then(Value::as_str) {
        return Some(["mark: ", mark].concat());
    }
    if let Some(name) = obj.get("name").and_then(Value::as_str) {
        return Some(["key: ", name].concat());
    }
    if let Some(chord) = obj
        .get("shortcut")
        .or_else(|| obj.get("chord"))
        .and_then(Value::as_str)
    {
        return Some(["shortcut: ", chord].concat());
    }
    if let Some(text) = obj.get("text").and_then(Value::as_str) {
        return Some(format!("text: {text:?}"));
    }
    let finite = |key: &str| obj.get(key)?.as_f64().filter(|n| n.is_finite());
    if let (Some(x), Some(y)) = (finite("x"), finite("y")) {
        return Some(format!("({x:.0}, {y:.0})"));
    }
    if let (Some(dx), Some(dy)) = (finite("dx"), finite("dy")) {
        return Some(format!("delta ({dx:.0}, {dy:.0})"));
    }
    if let (Some(w), Some(h)) = (finite("w"), finite("h")) {
        return Some(format!("{w:.0}x{h:.0}"));
    }
    if let Some(note) = obj.get("detail").and_then(Value::as_str) {
        return Some(note.to_owned());
    }
    None
}

/// `raw` without NUL bytes, cut to at most `MAX_TEXT_FIELD_BYTES` on a char boundary.
fn bound_field(raw: &str) -> String {
    if fits(raw) {
        return raw.to_owned();
    }
    bound_slow(raw.replace('\0', ""))
}

/// [`bound_field`] for a string already owned: kept as is when it fits, with no copy.
fn bound_owned(raw: String) -> String {
    if fits(&raw) {
        return raw;
    }
    bound_slow(raw.replace('\0', ""))
}

#[inline]
fn fits(raw: &str) -> bool {
    raw.len() <= MAX_TEXT_FIELD_BYTES && !raw.as_bytes().contains(&0)
}

/// Cut in place to the last char boundary at or before `MAX_TEXT_FIELD_BYTES`.
#[cold]
#[inline(never)]
fn bound_slow(mut cleaned: String) -> String {
    if cleaned.len() > MAX_TEXT_FIELD_BYTES {
        let mut end = MAX_TEXT_FIELD_BYTES;
        while !cleaned.is_char_boundary(end) {
            end -= 1;
        }
        cleaned.truncate(end);
    }
    cleaned
}

/// Builds an error message off the validation fast path.
#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}
