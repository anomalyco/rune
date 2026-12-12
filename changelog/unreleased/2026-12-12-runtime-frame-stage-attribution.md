- **Fine-grained runtime frame-stage attribution (`rtUninstrUs`).** Bracketed previously
  unattributed work inside `FrameStage::Runtime` into its matching sub-stages: input timer
  dispatch, spell pause ticks, drag-end/selection action dispatch, and popup pointer release into
  `FrameStage::Input`; motion catch-up, flight/keep capture and application, retained-layer pose
  stepping (`try_step_retained_pose_only` and `step_retained_present_after_motion`), and
  post-layout highlight reads into `FrameStage::Motion`; in-place `apply_live_sizes` into
  `FrameStage::Layout`; post-commit mount, scroll-request, visible-row, and interaction updates
  into `FrameStage::Commit`; and quiet-draw dirty versioned-shape repaints
  (`repaint_dirty_versioned_shapes`) into `FrameStage::Paint`. Nested stage guards subtract child
  spans cleanly without double-counting, reducing unattributed `rtUninstrUs` time in perf-monitor
  captures.