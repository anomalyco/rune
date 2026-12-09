- **Off-UI `.runecap` preparation and fast interval-preserving byte-budget trimming.** Exposed
  `rune::rewind::capture::prepare_from_runtime` to snapshot a `Send + 'static`, privacy-filtered
  `Runecap` on the UI thread (matching `freeze_from_runtime`, which now delegates directly to
  `prepare_from_runtime` + `encode_runecap`) so callers can run `encode_runecap` off the UI
  thread. Replaced `serde_json::Value` DOM assembly and repeated full-timeline halving in
  `encode_runecap` with a zero-DOM canonical JSON byte counter, O(1) indexed timeline-frame
  folding, single-buffer BLAKE3 packing, and `O(max_bytes)` suffix/prefix packing that drops
  heavy `timeline_frames` (and other large sections) before compact `perf_observations` and
  `frame_intervals` so jank-diagnosis timings survive over-budget captures.
