//! dotLottie `manifest.json` parsing (v1/v2 animation entries, initial selection, theme and
//! state-machine ids, and spec version detection).

use serde_json::Value;

use super::super::limits::{LottieError, LottieLimits};
use super::super::parse::{
    field_array, field_f64, field_i64, field_obj, field_str, parse_bounded_json,
};
use super::super::zip::ZipEntries;
use super::{
    DotLottieAnimationInfo, DotLottieLimits, DotLottieManifest, DotLottieVersion, strip_utf8_bom,
    validate_animation_id,
};

pub(super) fn parse_manifest(
    bytes: &[u8],
    entries: &ZipEntries,
    limits: &DotLottieLimits,
) -> Result<DotLottieManifest, LottieError> {
    let manifest_limits = LottieLimits {
        max_bytes: limits.max_manifest_bytes,
        max_json_depth: 32,
        max_json_values: 32_768,
        ..limits.lottie
    };
    let clean_bytes = strip_utf8_bom(bytes);
    let val = parse_bounded_json(clean_bytes, &manifest_limits)
        .map_err(|e| LottieError::InvalidManifest(e.to_string()))?;
    let root = val
        .as_object()
        .ok_or_else(|| LottieError::InvalidManifest("manifest.json root must be an object".into()))?;

    let raw_animations = field_array(root, "animations")
        .ok_or_else(|| LottieError::InvalidManifest("manifest.json missing `animations` array".into()))?;
    if raw_animations.is_empty() {
        return Err(LottieError::InvalidManifest(
            "manifest.json `animations` array is empty".into(),
        ));
    }
    if raw_animations.len() > limits.max_entries {
        return Err(LottieError::ArchiveEntryLimitExceeded {
            count: raw_animations.len(),
            max: limits.max_entries,
        });
    }

    let mut animations = Vec::with_capacity(raw_animations.len());
    for entry in raw_animations {
        let obj = entry
            .as_object()
            .ok_or_else(|| LottieError::InvalidManifest("animation entry must be an object".into()))?;
        let raw_id = field_str(obj, "id")
            .ok_or_else(|| LottieError::InvalidManifest("animation entry missing string `id`".into()))?;
        let id = validate_animation_id(raw_id)?.to_owned();
        if animations.iter().any(|a: &DotLottieAnimationInfo| a.id == id) {
            return Err(LottieError::InvalidManifest(format!(
                "duplicate animation id in manifest.json: {id}"
            )));
        }
        let name = field_str(obj, "name")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let speed = field_f64(obj, "speed").filter(|s| s.is_finite() && *s > 0.0);
        let loop_animation = obj.get("loop").map(|v| match v {
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_i64().is_some_and(|i| i != 0),
            _ => false,
        });
        let direction = field_i64(obj, "direction").and_then(|d| match d {
            1 => Some(1i8),
            -1 => Some(-1i8),
            _ => None,
        });
        let initial_theme = field_str(obj, "initialTheme")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let mut themes = Vec::new();
        if let Some(arr) = field_array(obj, "themes") {
            for t in arr {
                if let Some(s) = t.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    themes.push(s.to_owned());
                }
            }
        }
        animations.push(DotLottieAnimationInfo {
            id,
            name,
            speed,
            loop_animation,
            direction,
            initial_theme,
            themes,
        });
    }

    let initial_obj = field_obj(root, "initial");
    let initial_animation = initial_obj
        .and_then(|o| field_str(o, "animation"))
        .map(validate_animation_id)
        .transpose()?
        .map(str::to_owned);
    let initial_state_machine = initial_obj
        .and_then(|o| field_str(o, "stateMachine"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let themes = parse_id_list(root.get("themes"));
    let state_machines = parse_id_list(root.get("stateMachines"));

    let version_is_v2 = match root.get("version") {
        Some(Value::String(s)) => s.trim().starts_with('2'),
        Some(Value::Number(n)) => n.as_u64() == Some(2) || n.as_f64().is_some_and(|v| v >= 2.0),
        _ => false,
    };
    let layout_is_v2 = entries.order.iter().any(|p| p.starts_with("a/"));
    let version = if version_is_v2 || initial_obj.is_some() || layout_is_v2 {
        DotLottieVersion::V2
    } else {
        DotLottieVersion::V1
    };

    let generator = field_str(root, "generator")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let author = field_str(root, "author")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    Ok(DotLottieManifest {
        version,
        generator,
        author,
        initial_animation,
        initial_state_machine,
        animations,
        themes,
        state_machines,
    })
}

fn parse_id_list(val: Option<&Value>) -> Vec<String> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    // At most one id per entry, and entries are almost always valid ids.
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            out.push(s.to_owned());
        } else if let Some(id) = item
            .as_object()
            .and_then(|o| field_str(o, "id"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.push(id.to_owned());
        }
    }
    out
}
