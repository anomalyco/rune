//! Arbitrary vector clip-path builders on [`El`] backed by isolated `DstIn` / `DstOut` mask layers.

use super::*;
use crate::blend_mode::BlendMode;
use crate::shape::{ClipOp, FillRule, Path, Shape};

impl El {
    /// Clips this element's already-added fill and children to `path` (in the element's local
    /// point coordinates) using antialiased [`FillRule::NonZero`] intersection.
    ///
    /// Isolates the element into an offscreen layer and appends a non-interactive
    /// [`BlendMode::DstIn`] mask layer over its bounds, so it works on every GPU backend (without
    /// requiring a stencil attachment) and on `cpu_boot`. Call after adding the children to clip.
    pub fn clip_path(self, path: &Path) -> Self {
        self.clip_path_with(path, FillRule::NonZero, ClipOp::Intersect, true)
    }

    /// Clips this element's already-added fill and children against `path` under `rule`
    /// (including [`FillRule::InverseNonZero`] and [`FillRule::InverseEvenOdd`]) and `op`
    /// ([`ClipOp::Intersect`] or [`ClipOp::Difference`]), with optional edge antialiasing.
    ///
    /// Backed by an isolated offscreen layer plus a non-interactive [`BlendMode::DstIn`] (keep
    /// inside) or [`BlendMode::DstOut`] (remove inside) mask layer covering the element's bounds.
    /// Call after adding the children to clip.
    pub fn clip_path_with(self, path: &Path, rule: FillRule, op: ClipOp, anti_alias: bool) -> Self {
        let keep_inside = (op == ClipOp::Intersect) ^ rule.is_inverse();
        let base_rule = rule.non_inverse();
        let mask = if anti_alias {
            Shape::new().fill_path_with(path, base_rule, Color::WHITE)
        } else {
            Shape::new().fill_path_crisp_with(path, base_rule, Color::WHITE)
        };
        if mask.is_empty() {
            if !keep_inside {
                return self;
            }
            // Erase the entire isolated group with a solid DstOut rect so it is never dropped as
            // an empty mask layer.
            return self.layer_isolated(true).child(
                crate::el::el()
                    .absolute(0.0, 0.0)
                    .w_full()
                    .h_full()
                    .fill(Color::WHITE)
                    .blend_mode(BlendMode::DstOut),
            );
        }
        let mode = if keep_inside { BlendMode::DstIn } else { BlendMode::DstOut };
        self.layer_isolated(true).child(
            crate::el::canvas(mask)
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .blend_mode(mode),
        )
    }
}
