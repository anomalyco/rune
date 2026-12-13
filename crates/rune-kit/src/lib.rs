//! rune-kit: generic, themable components for Rune.
//!
//! Compatibility facade re-exporting [`rune_kit_core`] with its `studio` component set always
//! enabled, including when `rune-kit` is depended on with `default-features = false`. Every public
//! module, type, trait and helper resolves to [`rune_kit_core`]'s single canonical definition so
//! [`Kit`] and all component types share identical `TypeId`s across crates.

#![forbid(unsafe_code)]

#[allow(deprecated)]
pub use rune_kit_core::*;

#[cfg(test)]
mod tests {
    use std::any::TypeId;

    #[test]
    fn facade_core_and_theme_share_canonical_kit_and_studio_types() {
        assert_eq!(TypeId::of::<super::Kit>(), TypeId::of::<rune_kit_core::Kit>());
        assert_eq!(TypeId::of::<super::ButtonSkin>(), TypeId::of::<rune_kit_core::ButtonSkin>());
        assert_eq!(TypeId::of::<super::CodeEditor>(), TypeId::of::<rune_kit_core::CodeEditor>());
        assert_eq!(TypeId::of::<super::SortableHitPolicy>(), TypeId::of::<rune_kit_core::SortableHitPolicy>());
        assert_eq!(TypeId::of::<super::MasterDetail>(), TypeId::of::<rune_kit_core::MasterDetail>());
        let themed: &'static super::Kit = rune_theme_opencode::kit(true);
        let skin = super::ButtonSkin::for_variant(themed, super::ButtonVariant::Contrast);
        let _btn = super::Button::new("Save").skin(skin).build(themed);
        let edit = rune::TextEdit::new("fn main() {}");
        let _editor = super::CodeEditor::new(&edit).build(themed);
    }
}
