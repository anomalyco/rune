//! Readers of `accessibility_json()` and the AccessKit tree, and a key press, shared by the
//! accessibility tests.

use serde_json::Value;

use crate::edit::{Key, KeyEvent, Mods};
use crate::Runtime;

/// The node keyed `key` in an `accessibility_json()` tree.
pub(super) fn find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v["key"] == key { return Some(v); }
    v["children"].as_array()?.iter().find_map(|c| find(c, key))
}

/// A node's `states`.
pub(super) fn states(v: &Value) -> Vec<&str> {
    v["states"].as_array().map_or(Vec::new(), |s| s.iter().filter_map(Value::as_str).collect())
}

/// A node's `actions`.
pub(super) fn actions(v: &Value) -> Vec<&str> {
    v["actions"].as_array().map_or(Vec::new(), |s| s.iter().filter_map(Value::as_str).collect())
}

/// The AccessKit node keyed `key`, with its id.
pub(super) fn ak_node<'a>(tree: &'a accesskit::TreeUpdate, key: &str) -> (accesskit::NodeId, &'a accesskit::Node) {
    tree.nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some(key))
        .map(|(id, n)| (*id, n))
        .unwrap_or_else(|| panic!("missing AccessKit node keyed {key:?}"))
}

/// Presses `key` and runs a frame.
pub(super) fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(0.0);
}
