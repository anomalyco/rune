- **Compact `WindowMonitor` storage & `ExportFrame` accessors.** `StageTimes` packs exclusive
  stage durations in 72 B (`u32` nanoseconds), `LatencyHistogram` packs its rolling window as
  `u32` nanoseconds with a per-slot breach bitset, and `ExportFrame` packs fields into `<= 144 B`
  with `EXPORT_FLAG_SATURATED` and method accessors (`work_us()`, `pacing_us()`,
  `input_to_frame_us()`, `ui_alloc_bytes()`, `stage_us()`, `stages_us()`, `host_spans_iter()`,
  `omitted_host_us()`, `runtime_uninstrumented_us()`, `top_system_us()`, `top_system_from()`)
  replacing direct public struct fields; `ExportRing` grows geometrically (`64 -> 128 -> ...`) and
  `HitState::rest` / `PaintKeep::rest` shrink hit twins against live hit counts with lazy `marks`.
