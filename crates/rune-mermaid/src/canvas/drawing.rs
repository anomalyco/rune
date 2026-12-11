//! Searchable label runs from a laid-out Mermaid diagram, not the syntax that produced it.

use std::rc::Rc;

use rune::{Color, TextHighlight};

use super::{Scene, scenes};
use crate::{DiagramStyle, Drawing, Hover, MermaidError};

/// One prepared layout. Its title and labels can be indexed once, then drawn again with
/// different text highlights without parsing the source or laying the diagram out again.
#[derive(Clone)]
pub struct DrawingModel {
    scene: Rc<Scene>,
    style: DiagramStyle,
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    src: Rc<str>,
}

/// Prepare the same layout as [`crate::render_drawing`], retaining it for text lookup.
pub fn prepare_drawing(
    src: &str,
    style: &DiagramStyle,
    hover: Hover,
    color: Color,
) -> Option<DrawingModel> {
    try_prepare_drawing(src, style, hover, color).ok()
}

/// Like [`prepare_drawing`], returning a [`MermaidError`] explaining why the source produced no
/// drawable diagram.
pub fn try_prepare_drawing(
    src: &str,
    style: &DiagramStyle,
    hover: Hover,
    color: Color,
) -> Result<DrawingModel, MermaidError> {
    let hover = (hover != Hover::Off).then_some((hover, color));
    let scene = scenes::built(src, style, hover, None).0?;
    Ok(DrawingModel {
        scene,
        style: *style,
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        src: Rc::from(src),
    })
}

impl DrawingModel {
    /// `(element key, shown text)` in drawing order. Includes a displayed title, but not
    /// node IDs, source comments or the duplicate paint used to light a label on hover.
    pub fn labels(&self) -> impl Iterator<Item = (&str, &str)> {
        self.scene
            .title
            .as_deref()
            .map(|s| ("title", s))
            .into_iter()
            .chain(
                self.scene
                    .label_keys
                    .iter()
                    .zip(&self.scene.labels)
                    .map(|((key, _), l)| (key.as_str(), l.text.as_str())),
            )
    }

    /// Whether text ranges for `other` still describe this exact layout.
    pub fn same_layout(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.scene, &other.scene)
    }

    /// Draw with UTF-8 byte ranges local to each label. Keys are the ones returned by
    /// [`Self::labels`]. A hover copy uses the same marks as the label underneath it.
    pub fn draw(&self, marks: impl Fn(&str) -> Vec<TextHighlight>) -> Drawing {
        let (el, size) = self.scene.drawing(&self.style, Some(&marks));
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            Drawing::new(el, size, self.scene.clone(), self.style)
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            Drawing::new(el, size, self.style, self.src.clone())
        }
    }

    /// Serializes this laid-out diagram as a static, self-contained framed-card SVG document
    /// (surface fill, border, padding, title, fitted scale, paths, and measured `<text>` labels).
    pub fn to_svg(&self) -> String {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            super::svg::render(&self.scene, &self.style, true)
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            crate::wasm_host::render_svg(&self.src, &self.style, true).unwrap_or_default()
        }
    }

    /// Like [`Self::to_svg`], without the surrounding surface card frame or card padding.
    pub fn to_svg_bare(&self) -> String {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            super::svg::render(&self.scene, &self.style, false)
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            crate::wasm_host::render_svg(&self.src, &self.style, false).unwrap_or_default()
        }
    }
}
