//! Pure-Rust registry, validation, and JSON payload helpers backing the `wasm32`
//! JavaScript-facing island bridge (`platform::web::islands::js_bridge`).

use std::rc::Rc;

/// Default JSON payload forwarded when `mount_rune_island` omits `props_json` (or passes only
/// whitespace).
pub(crate) const DEFAULT_PROPS_JSON: &str = "{}";

/// Default JSON detail payload forwarded when `IslandHost::emit` receives blank JSON.
pub(crate) const DEFAULT_EVENT_DETAIL_JSON: &str = "null";

/// Fallback logical size `(width, height)` in points for islands registered through
/// `register_json_island` when the host element has no explicit CSS box yet.
pub(crate) const DEFAULT_ISLAND_SIZE: (f32, f32) = (300.0, 150.0);

/// Error message returned when updating an island handle after it has been unmounted or closed.
pub(crate) const UNMOUNTED_ERROR: &str = "rune island has been unmounted";

/// Type-erased factory closure stored in [`JsIslandRegistry`].
pub(crate) type IslandFactory<H, I> = Rc<dyn Fn(H, &str) -> Result<I, String>>;

/// Validates a JavaScript-facing island registration or mount name.
pub(crate) fn validate_island_name(name: &str) -> Result<&str, String> {
    if name.trim().is_empty() {
        return Err("island name must not be empty".into());
    }
    if name.contains('\0') {
        return Err("island name must not contain NUL bytes".into());
    }
    Ok(name)
}

/// Validates a DOM `CustomEvent` type emitted by an island.
pub(crate) fn validate_event_type(event_type: &str) -> Result<&str, String> {
    if event_type.trim().is_empty() {
        return Err("island event type must not be empty".into());
    }
    if event_type.contains('\0') {
        return Err("island event type must not contain NUL bytes".into());
    }
    Ok(event_type)
}

/// Normalizes optional initial props JSON, turning `None` or blank input into `"{}"`.
pub(crate) fn normalize_props_json(props_json: Option<&str>) -> &str {
    match props_json {
        Some(raw) if !raw.trim().is_empty() => raw,
        _ => DEFAULT_PROPS_JSON,
    }
}

/// Normalizes an outgoing event detail JSON string, turning blank input into `"null"`.
pub(crate) fn normalize_event_detail_json(detail_json: &str) -> &str {
    if detail_json.trim().is_empty() {
        DEFAULT_EVENT_DETAIL_JSON
    } else {
        detail_json
    }
}

/// Parses a JSON props string into an owned [`rune_json::Value`].
pub(crate) fn parse_props_value(props_json: &str) -> Result<rune_json::Value, String> {
    rune_json::parse_owned(props_json).map_err(|err| format!("invalid island props JSON: {err}"))
}

/// Serializes a [`rune_json::Value`] event detail payload into compact JSON.
pub(crate) fn encode_event_value(detail: &rune_json::Value) -> Result<String, String> {
    rune_json::to_string(detail)
        .map_err(|err| format!("failed to serialize island event detail: {err}"))
}

/// Named registry of JavaScript-mountable island factories.
///
/// Lookups clone the [`Rc`] and mutations return any replaced or removed factory so callers can
/// release their `RefCell` borrow before invoking or dropping user closures.
pub(crate) struct JsIslandRegistry<H, I> {
    entries: Vec<(String, IslandFactory<H, I>)>,
}

impl<H, I> Default for JsIslandRegistry<H, I> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl<H, I> JsIslandRegistry<H, I> {
    /// Registers `factory` under `name`, replacing and returning any previous factory for `name`.
    pub(crate) fn register(
        &mut self,
        name: String,
        factory: IslandFactory<H, I>,
    ) -> Result<Option<IslandFactory<H, I>>, String> {
        validate_island_name(&name)?;
        if let Some((_, existing)) = self.entries.iter_mut().find(|(key, _)| *key == name) {
            return Ok(Some(std::mem::replace(existing, factory)));
        }
        self.entries.push((name, factory));
        Ok(None)
    }

    /// Removes and returns the factory registered under `name`, if present.
    pub(crate) fn unregister(&mut self, name: &str) -> Option<IslandFactory<H, I>> {
        let pos = self.entries.iter().position(|(key, _)| key == name)?;
        Some(self.entries.swap_remove(pos).1)
    }

    /// Returns a cloned handle to the factory registered under `name`, if present.
    pub(crate) fn get(&self, name: &str) -> Option<IslandFactory<H, I>> {
        self.entries
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, factory)| Rc::clone(factory))
    }
}

/// Single-instance lifecycle slot ensuring idempotent teardown and safe re-entrant access.
pub(crate) struct ActiveIslandSlot<M: ?Sized, C> {
    active: Option<(Rc<M>, C)>,
}

impl<M: ?Sized, C> ActiveIslandSlot<M, C> {
    /// Wraps a freshly mounted island alongside its owned host-DOM cleanup guard.
    pub(crate) fn new(mounted: Rc<M>, cleanup: C) -> Self {
        Self {
            active: Some((mounted, cleanup)),
        }
    }

    /// Clones the mounted island handle while still active, or returns `None` after unmount.
    pub(crate) fn mounted(&self) -> Option<Rc<M>> {
        self.active.as_ref().map(|(mounted, _)| Rc::clone(mounted))
    }

    /// Takes the active island and its cleanup guard once; subsequent calls return `None`.
    pub(crate) fn take(&mut self) -> Option<(Rc<M>, C)> {
        self.active.take()
    }
}
