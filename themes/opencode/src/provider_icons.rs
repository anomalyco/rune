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
use crate::pack::{
    MAX_ALIAS_DEPTH, MAX_DYNAMIC_ICONS, MAX_LEAKED_BYTES, alias_leak_bytes, check_pack_size, icon_leak_bytes,
    parse_body, parse_view, validate_name,
};

/// The providers that have a mark of their own embedded inline, in [`named`].
pub const NAMES: &[&str] = catalog::NAMES;

/// Desktop's stand-in for a provider with no mark of its own.
pub static FALLBACK: &Icon = &catalog::SYNTHETIC;

struct DynamicProviderIcons {
    icons: HashMap<&'static str, &'static Icon>,
    leaked_bytes: usize,
}

impl DynamicProviderIcons {
    fn new() -> Self {
        Self { icons: HashMap::new(), leaked_bytes: 0 }
    }
}

static HAS_DYNAMIC: AtomicBool = AtomicBool::new(false);
static DYNAMIC: OnceLock<RwLock<DynamicProviderIcons>> = OnceLock::new();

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
    guard.icons.get(id).copied()
}

/// Returns `true` once at least one icon has been registered via [`register_provider_icons_json`].
pub fn has_registered_pack() -> bool {
    HAS_DYNAMIC.load(Ordering::Acquire)
}

/// Registers additional provider marks at runtime from a JSON object.
///
/// Each key is a provider `id`; each value is either an icon definition
/// `{"view": <positive number <= 16384>, "body": "<svg fragment>"}` or an alias string
/// `"<target_id>"` (including co-defined alias chains such as `a -> b -> synthetic`) that shares
/// `view` and `body` with an inline, previously registered, or co-defined icon.
///
/// Validation and cumulative memory/count caps are enforced atomically before any allocation or
/// insertion: if any entry is malformed, cyclic, exceeds limits, or references an unknown target,
/// no entries are registered and an [`IconPackError`] is returned. IDs that are already embedded
/// inline or already registered are skipped idempotently. Returns the count of newly registered
/// provider icons.
pub fn register_provider_icons_json(json: &str) -> Result<usize, IconPackError> {
    check_pack_size("provider", json)?;
    let root: Value =
        serde_json::from_str(json).map_err(|e| IconPackError::new(format!("invalid provider icon pack JSON: {e}")))?;
    let lock = DYNAMIC.get_or_init(|| RwLock::new(DynamicProviderIcons::new()));
    let mut guard = lock.write().map_err(|_| IconPackError::new("provider icon registry lock poisoned"))?;
    let added = register_into(&mut guard, &root)?;
    if added > 0 {
        HAS_DYNAMIC.store(true, Ordering::Release);
    }
    Ok(added)
}

fn register_into(state: &mut DynamicProviderIcons, root: &Value) -> Result<usize, IconPackError> {
    let Some(entries) = root.as_object() else {
        return Err(IconPackError::new("provider icon pack JSON root must be an object"));
    };

    let mut defs: Vec<(&str, f32, &str)> = Vec::new();
    let mut def_ids: HashSet<&str> = HashSet::new();
    let mut alias_order: Vec<(&str, &str)> = Vec::new();
    let mut alias_map: HashMap<&str, &str> = HashMap::new();

    for (id, value) in entries {
        validate_name("provider icon id", id)?;
        match value {
            Value::Object(obj) => {
                let view = parse_view(id, obj.get("view"))?;
                let body = parse_body(id, obj.get("body"))?;
                def_ids.insert(id.as_str());
                defs.push((id.as_str(), view, body));
            }
            Value::String(target) => {
                validate_name("provider icon alias target", target)?;
                alias_map.insert(id.as_str(), target.as_str());
                alias_order.push((id.as_str(), target.as_str()));
            }
            _ => {
                return Err(IconPackError::new(format!("provider icon {id:?} must be an object or alias string")));
            }
        }
    }

    // Resolve all alias chains (including co-defined chains like `a -> b -> synthetic`) and reject cycles.
    let mut resolved_aliases: Vec<(&str, &str)> = Vec::with_capacity(alias_order.len());
    for &(id, first_target) in &alias_order {
        let root_target = resolve_alias_root(id, first_target, &def_ids, &alias_map, &state.icons)?;
        resolved_aliases.push((id, root_target));
    }

    // Enforce cumulative icon count and leaked-byte caps atomically before any Box::leak or insert.
    let mut new_defs: Vec<(&str, f32, &str)> = Vec::new();
    let mut new_aliases: Vec<(&str, &str)> = Vec::new();
    let mut planned_leaked = 0usize;

    for (id, view, body) in defs {
        if catalog::inline_named(id).is_some() || state.icons.contains_key(id) {
            continue;
        }
        planned_leaked = planned_leaked.saturating_add(icon_leak_bytes(id.len(), body.len()));
        new_defs.push((id, view, body));
    }
    for (id, root_target) in resolved_aliases {
        if catalog::inline_named(id).is_some() || state.icons.contains_key(id) {
            continue;
        }
        planned_leaked = planned_leaked.saturating_add(alias_leak_bytes(id.len()));
        new_aliases.push((id, root_target));
    }

    let planned_icons = new_defs.len().saturating_add(new_aliases.len());
    if state.icons.len().saturating_add(planned_icons) > MAX_DYNAMIC_ICONS {
        return Err(IconPackError::new(format!(
            "provider icon registry exceeds maximum of {MAX_DYNAMIC_ICONS} dynamic icons"
        )));
    }
    if state.leaked_bytes.saturating_add(planned_leaked) > MAX_LEAKED_BYTES {
        return Err(IconPackError::new(format!(
            "provider icon registry exceeds maximum of {MAX_LEAKED_BYTES} dynamic bytes"
        )));
    }

    let mut added = 0usize;
    for (id, view, body) in new_defs {
        let name: &'static str = Box::leak(id.to_owned().into_boxed_str());
        let body: &'static str = Box::leak(body.to_owned().into_boxed_str());
        let icon: &'static Icon = Box::leak(Box::new(Icon { name, view, body }));
        state.icons.insert(name, icon);
        state.leaked_bytes = state.leaked_bytes.saturating_add(icon_leak_bytes(name.len(), body.len()));
        added += 1;
    }

    for (id, root_target) in new_aliases {
        let Some(target_icon) = catalog::inline_named(root_target).or_else(|| state.icons.get(root_target).copied())
        else {
            continue;
        };
        let name: &'static str = Box::leak(id.to_owned().into_boxed_str());
        let icon: &'static Icon = Box::leak(Box::new(Icon { name, view: target_icon.view, body: target_icon.body }));
        state.icons.insert(name, icon);
        state.leaked_bytes = state.leaked_bytes.saturating_add(alias_leak_bytes(name.len()));
        added += 1;
    }

    Ok(added)
}

fn resolve_alias_root<'a>(
    id: &'a str,
    first_target: &'a str,
    def_ids: &HashSet<&'a str>,
    alias_map: &HashMap<&'a str, &'a str>,
    registered: &HashMap<&'static str, &'static Icon>,
) -> Result<&'a str, IconPackError> {
    let mut cur = first_target;
    let mut seen: HashSet<&'a str> = HashSet::new();
    seen.insert(id);
    for _ in 0..MAX_ALIAS_DEPTH {
        if !seen.insert(cur) {
            return Err(IconPackError::new(format!("provider icon {id:?} has a cyclic alias involving {cur:?}")));
        }
        if def_ids.contains(cur) || catalog::inline_named(cur).is_some() || registered.contains_key(cur) {
            return Ok(cur);
        }
        let Some(&next) = alias_map.get(cur) else {
            return Err(IconPackError::new(format!("provider icon {id:?} aliases unknown target {cur:?}")));
        };
        cur = next;
    }
    Err(IconPackError::new(format!("provider icon {id:?} exceeds maximum alias chain depth ({MAX_ALIAS_DEPTH})")))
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

#[cfg(test)]
mod tests;
