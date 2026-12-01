- **Native Metal uses `MTLStorageMode::Private` for sampled textures on Apple Paravirtual GPUs.**
  `Apple Paravirtual device` in macOS virtual machines advertises `MTLGPUFamily::Apple1`, which
  previously opted glyph and image atlases into `MTLStorageMode::Shared` with direct CPU
  `replaceRegion` writes mixed with staged GPU blits while in flight. Paravirtual Metal devices now
  keep `MTLStorageMode::Private` and staged GPU blits only, matching `wgpu`, while physical Apple
  Silicon Macs keep `MTLStorageMode::Shared`.
