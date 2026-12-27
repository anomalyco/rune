//! Placement and `zwlr_layer_shell_v1` configuration updates for [`LayerSurface`].

use super::*;

/// Double-buffered layer, placement, and scale/viewport updates held until the next commit or
/// buffer presentation so geometry changes land with the buffer drawn for them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct StagedSurfaceState {
    pub layer: Option<Layer>,
    pub placement: Option<placement_machine::LayerGeometry>,
    pub scale_and_size: Option<((f32, f32), scale_machine::SurfaceScale)>,
    /// Last `zwlr_layer_surface_v1.set_anchor` emitted on the wire (by `flush_staged` or
    /// `request_size_configure`); not itself a pending staged update.
    pub last_sent_anchor: Option<Anchor>,
}

impl LayerSurface {
    pub fn set_placement(&mut self, placement: Option<OverlayPlacement>) {
        self.options.placement = placement;
        let dirty = self.stage_catcher_exclusive_zone();
        self.finish_catcher_config_update(dirty);
    }

    pub fn set_pointer_edge(&mut self, policy: crate::PointerEdgePolicy) {
        self.pointer_edge = policy;
    }

    pub fn set_pointer_insets(&mut self, insets: [f32; 4]) {
        self.options.pointer_insets = insets;
    }

    /// Latest staged or flushed display-local surface origin and pointer anchor.
    pub fn resolved_placement(&self) -> Option<((f32, f32), Option<(f32, f32)>)> {
        let origin = self.staged.placement.and_then(|g| g.origin).or(self.state.surface_origin)?;
        Some((origin, self.pointer_anchor))
    }

    /// True when the bound `zwlr_layer_surface_v1` supports live `set_layer` (protocol v2+).
    pub fn supports_set_layer(&self) -> bool {
        self.role.layer().is_some_and(|layer| placement_machine::supports_live_layer_change(layer.version()))
    }

    /// Updates layer choice, exclusive zone, and edge-spanning policy; stages `set_layer` on v2+
    /// when the layer changed (emitted on [`Self::flush_staged`] / [`Self::commit`]) and keeps any
    /// active outside-press catcher's layer, exclusive zone, and overlay-local holes in sync now.
    pub fn set_layer_config(&mut self, config: crate::overlay::wayland_layer::WaylandLayerConfig) {
        let mut catcher_dirty = false;
        if config.layer != self.layer_config.layer
            && let Some(layer) = self.role.layer()
            && placement_machine::supports_live_layer_change(layer.version())
        {
            self.staged.layer = Some(wayland_layer(config.layer));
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

    /// Computes and stages `zwlr_layer_surface_v1` placement geometry without sending wire
    /// requests until [`Self::flush_staged`] or [`Self::commit`].
    pub fn place(&mut self, at: Placement) {
        if self.role.layer().is_none() { return; }
        self.staged.placement = Some(placement_machine::compute_with_policy_and_insets(
            at,
            self.options.placement,
            self.layer_config,
            self.output_area,
            self.pointer_anchor,
            self.pointer_edge,
            self.options.pointer_insets,
        ));
    }

    /// Stages full placement geometry for `at` and sends `set_anchor` (before `set_size`, only
    /// when a stretched axis is `0` and the anchor differs from the last anchor sent on the wire)
    /// followed by `set_size` so the compositor can emit `configure` while margins, layer, and
    /// scale remain staged for the post-configure buffer present.
    pub fn request_size_configure(&mut self, at: Placement) {
        self.place(at);
        let Some(geom) = self.staged.placement else { return };
        let anchor = wayland_anchor(geom.anchor);
        let send_anchor = (geom.size.0 == 0 || geom.size.1 == 0)
            && self.staged.last_sent_anchor != Some(anchor);
        if let Some(layer) = self.role.layer() {
            if send_anchor {
                layer.set_anchor(anchor);
                self.staged.last_sent_anchor = Some(anchor);
            }
            layer.set_size(geom.size.0, geom.size.1);
        }
    }

    /// True when any layer, placement, or scale/viewport update is staged for the next commit.
    pub fn has_staged(&self) -> bool {
        self.staged.layer.is_some()
            || self.staged.placement.is_some()
            || self.staged.scale_and_size.is_some()
    }

    /// True when a `zwlr_layer_surface_v1` layer or placement update is staged (excludes
    /// `scale_and_size`, which must wait for a compatible buffer, and returns `false` for
    /// `ext_session_lock_surface_v1` roles without a layer proxy).
    pub fn has_staged_geometry(&self) -> bool {
        self.role.layer().is_some()
            && (self.staged.layer.is_some() || self.staged.placement.is_some())
    }

    /// Emits only staged `layer` and `placement` requests without committing `wl_surface`,
    /// leaving `scale_and_size` staged until a compatible buffer is presented.
    pub fn flush_staged_geometry_only(&mut self) -> bool {
        if self.role.layer().is_none() {
            self.staged.layer = None;
            self.staged.placement = None;
            return false;
        }
        let mut flushed = false;
        if let Some(wl_layer) = self.staged.layer.take() {
            if let Some(layer) = self.role.layer() {
                layer.set_layer(wl_layer);
            }
            flushed = true;
        }
        if let Some(geom) = self.staged.placement.take() {
            if let Some(layer) = self.role.layer() {
                let anchor = wayland_anchor(geom.anchor);
                layer.set_exclusive_zone(geom.exclusive_zone);
                layer.set_size(geom.size.0, geom.size.1);
                layer.set_anchor(anchor);
                self.staged.last_sent_anchor = Some(anchor);
                layer.set_margin(geom.margins.0, geom.margins.1, geom.margins.2, geom.margins.3);
            }
            self.state.surface_origin = geom.origin;
            self.on_overlay_placed(geom);
            flushed = true;
        }
        flushed
    }

    /// Emits staged layer, placement, and scale/viewport requests without committing `wl_surface`,
    /// returning `true` when at least one staged item was drained.
    pub fn flush_staged(&mut self) -> bool {
        let mut flushed = self.flush_staged_geometry_only();
        if let Some((logical, scale)) = self.staged.scale_and_size.take() {
            self.apply_scale_and_size(logical, scale);
            flushed = true;
        }
        flushed
    }
}
