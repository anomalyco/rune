//! Unpainted-rectangle narrowing of the proven scroll interval on [`OpenRetainedCapture`].

use super::super::OpenRetainedCapture;
use crate::pose::{POSE_AXIS_X, POSE_AXIS_Y};
use crate::types::sanitize_scale;

impl OpenRetainedCapture {
    /// Narrows `proven_interval` strictly away from an omitted/unpainted device-pixel rectangle
    /// `[x0, y0, x1, y1]` (already intersected with the node's authored inner clip).
    pub fn note_unpainted_px(&mut self, rect_px: [f32; 4]) {
        if self.spec.scroll.is_none()
            || !(rect_px[2] > rect_px[0] && rect_px[3] > rect_px[1])
            || !rect_px.iter().all(|v| v.is_finite())
        {
            return;
        }
        let s = sanitize_scale(self.dpi_scale);
        let lx0 = rect_px[0] / s - self.base_bounds.x + self.baked_scroll_offset.x;
        let ly0 = rect_px[1] / s - self.base_bounds.y + self.baked_scroll_offset.y;
        let lx1 = rect_px[2] / s - self.base_bounds.x + self.baked_scroll_offset.x;
        let ly1 = rect_px[3] / s - self.base_bounds.y + self.baked_scroll_offset.y;
        self.note_unpainted_local([lx0, ly0, lx1, ly1]);
    }

    /// Narrows `proven_interval` strictly away from a content-local unpainted rectangle
    /// `[lx0, ly0, lx1, ly1]` (logical points).
    pub fn note_unpainted_local(&mut self, local: [f32; 4]) {
        let [lx0, ly0, lx1, ly1] = local;
        if self.spec.scroll.is_none()
            || !(lx1 > lx0 && ly1 > ly0)
            || !local.iter().all(|v| v.is_finite())
        {
            return;
        }
        let scrolls_x = (self.scroll_axes_mask & POSE_AXIS_X) != 0;
        let scrolls_y = (self.scroll_axes_mask & POSE_AXIS_Y) != 0;
        let vis_left = self.baked_scroll_offset.x;
        let vis_right = vis_left + self.base_bounds.w.max(0.0);
        let vis_top = self.baked_scroll_offset.y;
        let vis_bottom = vis_top + self.base_bounds.h.max(0.0);

        let x_lo = if scrolls_x {
            self.proven_interval.min_x.min(vis_left)
        } else {
            vis_left
        };
        let x_hi = if scrolls_x {
            self.proven_interval.max_x.max(vis_right)
        } else {
            vis_right
        };
        let y_lo = if scrolls_y {
            self.proven_interval.min_y.min(vis_top)
        } else {
            vis_top
        };
        let y_hi = if scrolls_y {
            self.proven_interval.max_y.max(vis_bottom)
        } else {
            vis_bottom
        };

        if scrolls_y && lx1 > x_lo && lx0 < x_hi {
            self.culled_any = true;
            if (ly0 <= vis_top && ly1 >= vis_bottom) || (ly0 >= vis_top && ly1 <= vis_bottom) {
                self.proven_interval.max_y = self.proven_interval.min_y;
            } else if ly0 >= vis_top && ly0 < self.proven_interval.max_y {
                self.proven_interval.max_y = ly0.max(self.proven_interval.min_y);
            } else if ly0 < vis_top && ly1 <= vis_bottom && ly1 > self.proven_interval.min_y {
                self.proven_interval.min_y = ly1.min(self.proven_interval.max_y);
            }
        }
        if scrolls_x && ly1 > y_lo && ly0 < y_hi {
            self.culled_any = true;
            if (lx0 <= vis_left && lx1 >= vis_right) || (lx0 >= vis_left && lx1 <= vis_right) {
                self.proven_interval.max_x = self.proven_interval.min_x;
            } else if lx0 >= vis_left && lx0 < self.proven_interval.max_x {
                self.proven_interval.max_x = lx0.max(self.proven_interval.min_x);
            } else if lx0 < vis_left && lx1 <= vis_right && lx1 > self.proven_interval.min_x {
                self.proven_interval.min_x = lx1.min(self.proven_interval.max_x);
            }
        }
    }
}
