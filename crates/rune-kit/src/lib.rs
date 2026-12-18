//! rune-kit: generic, themable components for Rune.
//!
//! Compatibility facade re-exporting [`rune_kit_core`] with `syntax` and `studio` enabled by
//! default. Consumers can opt out with `default-features = false` and enable only the features
//! they use (such as `syntax`, `markdown`, `mermaid`, `math`, or individual studio widgets). Every
//! public module, type, trait and helper resolves to [`rune_kit_core`]'s single canonical
//! definition so [`Kit`] and all component types share identical `TypeId`s across crates.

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
        assert_eq!(TypeId::of::<super::TreeSelectCause>(), TypeId::of::<rune_kit_core::TreeSelectCause>());
        let themed: &'static super::Kit = rune_theme_opencode::kit(true);
        let skin = super::ButtonSkin::for_variant(themed, super::ButtonVariant::Contrast);
        let _btn = super::Button::new("Save").skin(skin).build(themed);
        #[cfg(feature = "studio")]
        {
            assert_eq!(TypeId::of::<super::MasterDetail>(), TypeId::of::<rune_kit_core::MasterDetail>());
            assert_eq!(TypeId::of::<super::GridEditState>(), TypeId::of::<rune_kit_core::GridEditState>());
            assert_eq!(TypeId::of::<super::GridCommitKind>(), TypeId::of::<rune_kit_core::GridCommitKind>());
            assert_eq!(TypeId::of::<super::GridColumn>(), TypeId::of::<rune_kit_core::GridColumn>());
            assert_eq!(TypeId::of::<super::CodeEditor>(), TypeId::of::<rune_kit_core::CodeEditor>());
            assert_eq!(
                TypeId::of::<super::SortableHitPolicy>(),
                TypeId::of::<rune_kit_core::SortableHitPolicy>(),
            );
            let edit = rune::TextEdit::new("fn main() {}");
            let _editor = super::CodeEditor::new(&edit).build(themed);
        }
    }
}
