- **Pipeline caches on macOS's native Metal backend.** Its devices offer
  `Features::PIPELINE_CACHE` (Rune's own device turns it on): a `wgpu::PipelineCache` keeps the GPU
  code of the pipelines made with it in an `MTLBinaryArchive`, `get_data` saves it, and a cache made
  from those bytes on a later launch makes the same pipelines without compiling them for the GPU
  (a compute renderer's pipelines in milliseconds instead of hundreds of milliseconds cold). A
  cache's data names its GPU and macOS build; data for another, damaged data or another format
  starts an empty cache and compiles as before, never an error. wgpu's Metal backend has no
  pipeline caches, so check the feature.
