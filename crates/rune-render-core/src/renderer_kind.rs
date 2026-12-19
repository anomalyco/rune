//! Backend-kind classification (`RendererKind`) for the active presentation path, selectable via
//! `OverlaySpec::renderer` and queried inside views via `Cx::renderer_kind`, and window-scoped
//! settled rendering tier (`RenderTier`), queried via `Cx::render_tier`.

pub use rune_core::renderer_kind::{BlurPolicy, RenderTier, RendererKind};
