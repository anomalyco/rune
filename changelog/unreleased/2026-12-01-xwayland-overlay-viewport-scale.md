- **XWayland overlays on fractional-scale Wayland displays now size their GPU surface, layout
  viewport, hit regions, and pointer bounds to the XWayland window.** On GNOME Wayland at 125%
  scaling (where `wl_output` reports integer scale 2 while XWayland RandR and `Xft.dpi` size a
  full-screen overlay to the true logical display area), Rune previously kept the smaller
  `wl_output` logical size for layout, rendering, and pointer bounds, cutting off pointer input
  before the right and bottom edges. Full-screen and content-sized Wayland overlays also resolve
  display logical area through `zxdg_output_v1` rather than winit's integer `wl_output` scale.
