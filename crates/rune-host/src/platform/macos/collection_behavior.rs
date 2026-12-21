//! Runtime updates to `NSWindow.collectionBehavior` (and adopted `NSPanel`s).

use rune_objc::app_kit::NSWindowCollectionBehavior;

use super::{Panel, geometry::rune_ns_window};
use crate::window::handle::requests::resolve_window_collection_behavior;

const _: () = {
    assert!(NSWindowCollectionBehavior::Default.0 == 0);
    assert!(NSWindowCollectionBehavior::FullScreenDisallowsTiling.0 == 1 << 12);
};

/// Applies `behavior` to a live ordinary macOS window (`None` restores
/// `NSWindowCollectionBehavior::Default`, i.e. `0`), sanitizing mutually exclusive space flags.
#[doc(hidden)] pub fn apply_window(window: &winit::window::Window, behavior: Option<usize>) {
    if let Some(ns) = rune_ns_window(window) {
        ns.set_collection_behavior(NSWindowCollectionBehavior(
            resolve_window_collection_behavior(behavior),
        ));
    }
}

/// Applies a resolved `NSWindow.collectionBehavior` mask to an adopted non-activating `NSPanel`.
#[doc(hidden)] pub fn apply_panel(panel: &Panel, bits: usize) {
    panel.panel_ref().set_collection_behavior(NSWindowCollectionBehavior(
        crate::window::spec::sanitize_collection_behavior(bits),
    ));
}
