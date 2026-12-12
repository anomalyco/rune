//! Placement and `zwlr_layer_shell_v1` configuration updates for [`LayerSurface`].

use super::*;

impl LayerSurface {
    pub fn set_placement(&mut self, placement: Option<OverlayPlacement>) {
        self.options.placement = placement;
        let dirty = self.stage_catcher_exclusive_zone();
        self.finish_catcher_config_update(dirty);
    }

    pub fn set_pointer_edge(&mut self, policy: crate::PointerEdgePolicy) {
        self.pointer_edge = policy;
    }

    /// True when the bound `zwlr_layer_surface_v1` supports live `set_layer` (protocol v2+).
    pub fn supports_set_layer(&self) -> bool {
        self.role.layer().is_some_and(|layer| placement_machine::supports_live_layer_change(layer.version()))
    }

    /// Updates layer choice, exclusive zone, and edge-spanning policy; sends `set_layer` on v2+
    /// when the layer changed and keeps any active outside-press catcher's layer, exclusive zone,
    /// and overlay-local holes in sync (caller commits the overlay surface with `place` + `commit`).
    pub fn set_layer_config(&mut self, config: crate::overlay::wayland_layer::WaylandLayerConfig) {
        let mut catcher_dirty = false;
        if config.layer != self.layer_config.layer
            && let Some(layer) = self.role.layer()
            && placement_machine::supports_live_layer_change(layer.version())
        {
            let wl_layer = wayland_layer(config.layer);
            layer.set_layer(wl_layer);
            catcher_dirty |= self.stage_catcher_layer(config.layer);
        }
        self.layer_config = config;
        catcher_dirty |= self.stage_catcher_exclusive_zone();
        self.finish_catcher_config_update(catcher_dirty);
    }

    /// Updates the output logical area and display-local pointer anchor used by
    /// `OverlayPlacement::AtPointer` and origin tracking on live placement updates.
    pub fn set_pointer_context(&mut self, output_area: Option<(f32, f32)>, pointer_anchor: Option<(f32, f32)>) {
        self.output_area = output_area;
        self.pointer_anchor = pointer_anchor;
    }

    pub fn place(&mut self, at: Placement) {
        let Some(layer) = self.role.layer() else { return };
        let geom = placement_machine::compute_with_policy(
            at,
            self.options.placement,
            self.layer_config,
            self.output_area,
            self.pointer_anchor,
            self.pointer_edge,
        );
        self.state.surface_origin = geom.origin;
        layer.set_exclusive_zone(geom.exclusive_zone);
        layer.set_size(geom.size.0, geom.size.1);
        layer.set_anchor(wayland_anchor(geom.anchor));
        layer.set_margin(geom.margins.0, geom.margins.1, geom.margins.2, geom.margins.3);
        self.on_overlay_placed(geom);
    }
}
