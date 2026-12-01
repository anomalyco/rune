- **Adopt an app-owned wgpu device via `Gpu::try_from_wgpu` and `App::with_gpu`.** Apps that
  already render on their own `wgpu::Device` can now wrap their `Instance`, `Adapter`, `Device`,
  and `Queue` with `rune::Gpu::try_from_wgpu` (which validates adapter/device consistency and
  Rune's minimum renderer limits and installs Rune's device-lost and uncaptured-error handlers)
  and hand it to `App::with_gpu` or `WindowSpec::with_gpu`. Windowed, web, and headless
  (`--snap`, `--tree`, `--script`, `--desktop`) runs draw directly on that device without CPU
  copies, skipping CPU-first startup and prewarm takeover and verifying
  `adapter.is_surface_supported(&surface)` when opening a surface.
