- **Faster partial-damage rendering with inline clips and offscreen layers.** `draw_layer_range`
  now intersects `Disposition::Inline` clips with the active partial-damage bound and skips empty
  intersections (avoiding zero-extent scissors and zero-pixel child draws), `units_into` /
  `cull_runs` cull individual interior instances inside plain rectangular inline `Kind::Layer`
  scopes without falsely marking `layers_reached`, and partial-damage frames skip encoding
  offscreen `Disposition::Render` and `ScrollFadeBlur` passes whose composite bounds (including
  blur, drop-shadow, motion-blur, and transform padding) do not intersect any armed damage
  rectangle while preserving nested parent-child and cached-layer dependencies.
