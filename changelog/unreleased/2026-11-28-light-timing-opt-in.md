- **rune-light times its passes only when asked, and glass without dispersion traces one ray.** `LightRenderer`
  no longer records two marker compute passes and a timestamp resolve every frame on devices with
  `TIMESTAMP_QUERY`: turn timing on with the new `LightRenderer::set_timing` (`timing` reads it). The first
  `read_timings` also turns it on and returns `None` until a timed frame was recorded. `glass.wgsl` samples a
  `Glass` with zero dispersion once at its IOR instead of eight times across the spectrum, and reuses the shape
  distance for its shadow.
