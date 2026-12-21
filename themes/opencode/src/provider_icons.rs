//! Provider marks Desktop draws (`@opencode/ui`'s `components/provider-icons/sprite.svg`), as
//! flattened Rune icons.
//!
//! When built with the `slim-web-icons` feature, only the core provider marks are embedded inline
//! so Frame 0 stays small; the remaining marks can be registered lazily at runtime via
//! [`register_provider_icons_json`].

mod catalog;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};

use rune::Icon;

use crate::IconPackError;
use crate::pack::{
    JsonScanner, MAX_ALIAS_DEPTH, MAX_DYNAMIC_ICONS, MAX_LEAKED_BYTES, alias_leak_bytes, check_pack_size,
    icon_leak_bytes, validate_name,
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

enum ProviderEntry<'a> {
    Def { view: f32, body: Cow<'a, str> },
    Alias(Cow<'a, str>),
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
    let entries = parse_provider_pack(json)?;
    let lock = DYNAMIC.get_or_init(|| RwLock::new(DynamicProviderIcons::new()));
    let mut guard = lock.write().map_err(|_| IconPackError::new("provider icon registry lock poisoned"))?;
    let added = apply_provider_pack(&mut guard, entries)?;
    if added > 0 {
        HAS_DYNAMIC.store(true, Ordering::Release);
    }
    Ok(added)
}

#[cfg(test)]
fn register_into(state: &mut DynamicProviderIcons, json: &str) -> Result<usize, IconPackError> {
    let entries = parse_provider_pack(json)?;
    apply_provider_pack(state, entries)
}

fn parse_provider_pack<'a>(json: &'a str) -> Result<HashMap<Cow<'a, str>, ProviderEntry<'a>>, IconPackError> {
    check_pack_size("provider", json)?;
    let mut scanner = JsonScanner::new("provider", json);
    if scanner.peek() != Some(b'{') {
        return Err(IconPackError::new("provider icon pack JSON root must be an object"));
    }
    let mut entries: HashMap<Cow<'a, str>, ProviderEntry<'a>> = HashMap::new();
    scanner.parse_object(|s, id| {
        validate_name("provider icon id", &id)?;
        match s.peek() {
            Some(b'{') => {
                let (view, body) = s.parse_icon_spec(&id)?;
                entries.insert(id, ProviderEntry::Def { view, body });
                Ok(())
            }
            Some(b'"') => {
                let target = s.parse_string()?;
                validate_name("provider icon alias target", &target)?;
                entries.insert(id, ProviderEntry::Alias(target));
                Ok(())
            }
            _ => Err(IconPackError::new(format!("provider icon {id:?} must be an object or alias string"))),
        }
    })?;
    scanner.finish()?;
    Ok(entries)
}

fn apply_provider_pack(
    state: &mut DynamicProviderIcons,
    entries: HashMap<Cow<'_, str>, ProviderEntry<'_>>,
) -> Result<usize, IconPackError> {
    // Resolve all alias chains (including co-defined chains like `a -> b -> synthetic`) and reject cycles.
    let mut resolved_aliases: Vec<(&str, &str)> = Vec::new();
    for (id, entry) in &entries {
        if let ProviderEntry::Alias(first_target) = entry {
            let root_target = resolve_alias_root(id, first_target, &entries, &state.icons)?;
            resolved_aliases.push((id.as_ref(), root_target));
        }
    }

    // Enforce cumulative icon count and leaked-byte caps atomically before any Box::leak or insert.
    let mut new_defs: Vec<(&str, f32, &str)> = Vec::new();
    let mut new_aliases: Vec<(&str, &str)> = Vec::new();
    let mut planned_leaked = 0usize;

    for (id, entry) in &entries {
        if let ProviderEntry::Def { view, body } = entry {
            let id = id.as_ref();
            if catalog::inline_named(id).is_some() || state.icons.contains_key(id) {
                continue;
            }
            planned_leaked = planned_leaked.saturating_add(icon_leak_bytes(id.len(), body.len()));
            new_defs.push((id, *view, body.as_ref()));
        }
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
    entries: &'a HashMap<Cow<'a, str>, ProviderEntry<'a>>,
    registered: &HashMap<&'static str, &'static Icon>,
) -> Result<&'a str, IconPackError> {
    let mut cur = first_target;
    let mut seen: HashSet<&'a str> = HashSet::new();
    seen.insert(id);
    for _ in 0..MAX_ALIAS_DEPTH {
        if !seen.insert(cur) {
            return Err(IconPackError::new(format!("provider icon {id:?} has a cyclic alias involving {cur:?}")));
        }
        match entries.get(cur) {
            Some(ProviderEntry::Def { .. }) => return Ok(cur),
            Some(ProviderEntry::Alias(next)) => {
                if catalog::inline_named(cur).is_some() || registered.contains_key(cur) {
                    return Ok(cur);
                }
                cur = next.as_ref();
            }
            None => {
                if catalog::inline_named(cur).is_some() || registered.contains_key(cur) {
                    return Ok(cur);
                }
                return Err(IconPackError::new(format!("provider icon {id:?} aliases unknown target {cur:?}")));
            }
        }
    }
    Err(IconPackError::new(format!("provider icon {id:?} exceeds maximum alias chain depth ({MAX_ALIAS_DEPTH})")))
}

/// Serializes all non-core provider marks (those omitted under `slim-web-icons`) into the JSON
/// pack format accepted by [`register_provider_icons_json`]. Shared SVG bodies are emitted as
/// alias strings.
#[cfg(not(feature = "slim-web-icons"))]
pub fn export_extra_json() -> String {
    let mut out = String::new();
    write_extra_json(&mut out).expect("provider icon pack JSON");
    out
}

#[cfg(not(feature = "slim-web-icons"))]
fn extra_entry(index: usize) -> Option<(&'static Icon, Option<&'static str>)> {
    let start = usize::from(*catalog::EXTRA_OFFS.get(index)?);
    let end = usize::from(*catalog::EXTRA_OFFS.get(index + 1)?);
    let id = core::str::from_utf8(catalog::EXTRA_KEYS.get(start..end)?).ok()?;
    let icon = catalog::inline_named(id)?;
    let alias_start = usize::from(*catalog::EXTRA_ALIAS_OFFS.get(index)?);
    let alias_end = usize::from(*catalog::EXTRA_ALIAS_OFFS.get(index + 1)?);
    let alias = if alias_start == alias_end {
        None
    } else {
        Some(core::str::from_utf8(catalog::EXTRA_ALIAS_KEYS.get(alias_start..alias_end)?).ok()?)
    };
    Some((icon, alias))
}

#[cfg(not(feature = "slim-web-icons"))]
fn write_extra_json(out: &mut String) -> Result<(), rune_json::JsonError> {
    let mut w = rune_json::JsonWriter::compact(out);
    w.begin_object()?;
    for index in 0..catalog::EXTRA_OFFS.len().saturating_sub(1) {
        if let Some((icon, alias)) = extra_entry(index) {
            match alias {
                Some(target) => w.field_str(icon.name, target)?,
                None => {
                    w.key(icon.name)?;
                    w.begin_object()?;
                    w.field_str("body", icon.body)?;
                    w.field_f64("view", f64::from(icon.view))?;
                    w.end_object()?;
                }
            }
        }
    }
    w.end_object()?;
    w.finish()
}

#[cfg(test)]
mod tests;
