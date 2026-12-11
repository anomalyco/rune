//! Provider marks Desktop draws (`@opencode/ui`'s `components/provider-icons/sprite.svg`), as
//! flattened Rune icons.
//!
//! When built with the `slim-web-icons` feature, only the core provider marks are embedded inline
//! so Frame 0 stays small; the remaining marks can be registered lazily at runtime via
//! [`register_provider_icons_json`].

mod catalog;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};

use rune::Icon;
use serde_json::Value;

use crate::IconPackError;

/// The providers that have a mark of their own embedded inline, in [`named`].
pub const NAMES: &[&str] = catalog::NAMES;

/// Desktop's stand-in for a provider with no mark of its own.
pub static FALLBACK: &Icon = &catalog::SYNTHETIC;

static HAS_DYNAMIC: AtomicBool = AtomicBool::new(false);
static DYNAMIC: OnceLock<RwLock<HashMap<&'static str, &'static Icon>>> = OnceLock::new();

/// Desktop's mark for provider `id`, if embedded inline or registered via
/// [`register_provider_icons_json`].
pub fn named(id: &str) -> Option<&'static Icon> {
    if let Some(icon) = catalog::inline_named(id) {
        return Some(icon);
    }
    if !HAS_DYNAMIC.load(Ordering::Acquire) {
        return None;
    }
    let guard = DYNAMIC.get()?.read().ok()?;
    guard.get(id).copied()
}

/// Returns `true` once at least one icon has been registered via [`register_provider_icons_json`].
pub fn has_registered_pack() -> bool {
    HAS_DYNAMIC.load(Ordering::Acquire)
}

/// Registers additional provider marks at runtime from a JSON object.
///
/// Each key is a provider `id`; each value is either an icon definition
/// `{"view": <positive number>, "body": "<svg fragment>"}` or an alias string `"<target_id>"`
/// that shares `view` and `body` with an inline, previously registered, or co-defined icon.
///
/// Validation is atomic: if any entry is malformed or references an unknown alias target, no
/// entries are registered and an [`IconPackError`] is returned. IDs that are already embedded
/// inline or already registered are skipped idempotently. Returns the count of newly registered
/// provider icons.
pub fn register_provider_icons_json(json: &str) -> Result<usize, IconPackError> {
    let root: Value =
        serde_json::from_str(json).map_err(|e| IconPackError::new(format!("invalid provider icon pack JSON: {e}")))?;
    let Some(entries) = root.as_object() else {
        return Err(IconPackError::new("provider icon pack JSON root must be an object"));
    };

    let mut defs: Vec<(&str, f32, &str)> = Vec::new();
    let mut def_ids: HashSet<&str> = HashSet::new();
    let mut aliases: Vec<(&str, &str)> = Vec::new();

    for (id, value) in entries {
        if id.is_empty() {
            return Err(IconPackError::new("provider icon id must not be empty"));
        }
        match value {
            Value::Object(obj) => {
                let view = parse_view(id, obj.get("view"))?;
                let body = parse_body(id, obj.get("body"))?;
                def_ids.insert(id.as_str());
                defs.push((id.as_str(), view, body));
            }
            Value::String(target) => {
                if target.is_empty() {
                    return Err(IconPackError::new(format!("provider icon {id:?} has an empty alias target")));
                }
                aliases.push((id.as_str(), target.as_str()));
            }
            _ => {
                return Err(IconPackError::new(format!("provider icon {id:?} must be an object or alias string")));
            }
        }
    }

    let lock = DYNAMIC.get_or_init(|| RwLock::new(HashMap::new()));
    let mut map = lock.write().map_err(|_| IconPackError::new("provider icon registry lock poisoned"))?;

    for &(id, target) in &aliases {
        let known = def_ids.contains(target) || catalog::inline_named(target).is_some() || map.contains_key(target);
        if !known {
            return Err(IconPackError::new(format!("provider icon {id:?} aliases unknown target {target:?}")));
        }
    }

    let mut added = 0usize;
    for (id, view, body) in defs {
        if catalog::inline_named(id).is_some() || map.contains_key(id) {
            continue;
        }
        let name: &'static str = Box::leak(id.to_owned().into_boxed_str());
        let body: &'static str = Box::leak(body.to_owned().into_boxed_str());
        let icon: &'static Icon = Box::leak(Box::new(Icon { name, view, body }));
        map.insert(name, icon);
        added += 1;
    }

    for (id, target) in aliases {
        if catalog::inline_named(id).is_some() || map.contains_key(id) {
            continue;
        }
        let Some(target_icon) = catalog::inline_named(target).or_else(|| map.get(target).copied()) else {
            continue;
        };
        let name: &'static str = Box::leak(id.to_owned().into_boxed_str());
        let icon: &'static Icon = Box::leak(Box::new(Icon { name, view: target_icon.view, body: target_icon.body }));
        map.insert(name, icon);
        added += 1;
    }

    if added > 0 {
        HAS_DYNAMIC.store(true, Ordering::Release);
    }
    Ok(added)
}

/// Serializes all non-core provider marks (those omitted under `slim-web-icons`) into the JSON
/// pack format accepted by [`register_provider_icons_json`]. Shared SVG bodies are emitted as
/// alias strings.
#[cfg(not(feature = "slim-web-icons"))]
pub fn export_extra_json() -> String {
    let mut map = serde_json::Map::new();
    for &(icon, alias) in catalog::EXTRA_ICONS {
        let value = match alias {
            Some(target) => Value::String(target.to_owned()),
            None => serde_json::json!({ "view": icon.view, "body": icon.body }),
        };
        map.insert(icon.name.to_owned(), value);
    }
    serde_json::to_string(&Value::Object(map)).expect("provider icon pack JSON")
}

pub(crate) fn parse_view(label: &str, value: Option<&Value>) -> Result<f32, IconPackError> {
    let Some(raw) = value.and_then(Value::as_f64) else {
        return Err(IconPackError::new(format!("icon {label:?} is missing numeric \"view\"")));
    };
    let view = raw as f32;
    if !view.is_finite() || view <= 0.0 {
        return Err(IconPackError::new(format!("icon {label:?} has invalid \"view\": {raw}")));
    }
    Ok(view)
}

pub(crate) fn parse_body<'a>(label: &str, value: Option<&'a Value>) -> Result<&'a str, IconPackError> {
    let Some(body) = value.and_then(Value::as_str) else {
        return Err(IconPackError::new(format!("icon {label:?} is missing string \"body\"")));
    };
    if body.is_empty() {
        return Err(IconPackError::new(format!("icon {label:?} has empty \"body\"")));
    }
    Ok(body)
}

#[cfg(test)]
mod tests;
