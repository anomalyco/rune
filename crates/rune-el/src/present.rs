#![forbid(unsafe_code)]

mod scroll_chrome;
#[doc(hidden)] pub use scroll_chrome::{ScrollChromeDriver, VerticalNativeBarSnapshot};
pub use rune_present::*;

impl crate::El {
    /// Marks this element's subtree as an opt-in Phase 1 independently presented retained 2D layer.
    ///
    /// Eligible subtrees capture their base GPU `Instance` buffer (`Arc<Vec<Instance>>`) at zero
    /// presenter translation and full authored child opacity (`1.0`), commit versioned
    /// [SceneSnapshot] / [ScenePatch] updates to the window's lazy presenter ([InlinePresenter] or
    /// native `ThreadedPresenter`), composite sampled translations, rectangular clips, and isolated
    /// group opacity back into the window's painter stream at this element's exact z-order slot,
    /// and hit-test pointer events against the exact [PresentedFrame] shown to the user while
    /// yielding to higher-z normal UI, portals, popovers, and modals.
    ///
    /// Subtrees with unsupported Phase 1 features (backdrop blur, active IME composition, external
    /// surfaces, turned/projective transforms, sticky/raised overlap, or non-rectangular clips)
    /// fall back automatically to the standard paint path without double-drawing.
    pub fn retained_layer(mut self, spec: RetainedLayerSpec) -> Self {
        if !rune_present::bridge::PresentBridge::ENABLED {
            return self;
        }
        rune_core::render_used::mark_retained_layer();
        self.cold_mut().retained_layer = Some(Box::new(spec));
        self
    }
}
