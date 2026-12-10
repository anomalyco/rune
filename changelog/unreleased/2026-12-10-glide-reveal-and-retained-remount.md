- **Long-jump animated virtual reveal state machine and narrower `RetainedRegion` remount fallback.**
  `Tx::scroll_center*` long jumps (`> 2` viewports away) now run through an explicit
  `GlideRevealState` (`Idle`, `Approaching`, `SettlingExact`), jumping once to the glide launch
  point with at most one frame-0 virtual commit and refining `GlideTo` against measured geometry
  once entering the destination overscan window. `CommitKind::Remount` now stays active when
  mounted `RetainedRegion`s remain inside staying reused virtual rows, falling back to full
  `Rebuild` only when a `RetainedRegion` is on the list container itself, leaves, or enters.
