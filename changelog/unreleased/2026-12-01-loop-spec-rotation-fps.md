- **`LoopSpec::fps` for paced rotations.** `LoopSpec::rotation(period).fps(hz)` samples a turning
  icon on its own timer (`LoopTrack::frame_interval`) at `hz` Hz (clamped to `>= 1.0` Hz;
  `Cycle::DISPLAY_RATE` / `0.0`, non-positive, or non-finite values stay at display rate, which
  remains the default), and `.fps(hz)` also updates `LoopSpec::cycle(..)`'s rate. The cadence rides
  in a new `LoopKind::RotationPaced { fps }` variant, keeping `LoopSpec` and `LoopKind::Rotation`
  unchanged so existing struct literals still build. **Build break only for exhaustive matches:** a
  `match` over `LoopKind` with no `_` arm needs a `RotationPaced` arm, and code matching
  `LoopKind::Rotation` to detect rotation loops should match both.
