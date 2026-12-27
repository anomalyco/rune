- **Additive `dx12-backend` feature for CPU-only Windows builds (#8958).** Windows DX12 GPU
  rendering, DXGI adapter probing, and precompiled `.dxbc` shader archives are now gated behind a
  default-on `dx12-backend` feature (mirroring Apple's `metal-backend`, implied by `direct-dx12`,
  and independent of `cpu-boot`, `uber-shaders`, and `full-runtime`). Windows GPU apps configured
  with `default-features = false` (without `direct-dx12`) must add `dx12-backend` to their `rune`
  features. Builds that omit `dx12-backend` and enable `cpu-boot` open eligible opaque windows
  directly on `CpuPainter` in permanent GPU-unavailable state (`RenderTier::SoftwareCpu`), keep
  explicit `.renderer(RendererKind::Cpu)` layered overlays working, and return an explicit startup
  error naming `dx12-backend` for windows or overlays that require a GPU.
