//! Shared Objective-C subclass registration for Rune's UIKit and Foundation subclasses.
//!
//! Every class Rune adds to the Objective-C runtime (`RuneView`, `RuneTextInput`, the text
//! position, range and selection-rect helpers) is built once into its own `OnceLock` and
//! registered on first use. [`rune_subclass`] owns that boilerplate so the call sites only say
//! what to add.

use std::ffi::CStr;
use std::sync::OnceLock;

use objc2::runtime::{AnyClass, ClassBuilder};

/// The class `name` subclassing `superclass`, built once by `add` and registered on first use.
///
/// `class` is the caller's own `OnceLock`, so each class keeps a per-call-site static rather
/// than a global map and lock. When the runtime already has the class (a second
/// `UIApplicationMain` relaunch), the existing class is returned instead of building another.
pub(in crate::platform::ios) fn rune_subclass(
    class: &'static OnceLock<&'static AnyClass>,
    name: &CStr,
    superclass: &CStr,
    add: impl FnOnce(&mut ClassBuilder),
) -> &'static AnyClass {
    *class.get_or_init(|| {
        let Some(parent) = AnyClass::get(superclass) else {
            panic!("rune: Objective-C {} class unavailable on iOS", superclass.to_string_lossy());
        };
        let Some(mut builder) = ClassBuilder::new(name, parent) else {
            return AnyClass::get(name).unwrap_or(parent);
        };
        add(&mut builder);
        builder.register()
    })
}
