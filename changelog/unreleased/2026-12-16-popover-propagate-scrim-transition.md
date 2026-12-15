- **Propagate `Popover::transition` to dismiss scrims (`Dismiss::transition`).** Added
  `Dismiss::transition(Transition)` and wired `Popover::build` to propagate its configured
  `Transition` to the mounted dismiss scrim when the caller has not set an explicit scrim
  transition (`Transition::none()` propagates as `Transition::none()`, while animated transitions
  propagate as opacity-only with matching springs so spatial offsets or scales never shift the
  full-window hit-target scrim). Fixes closing `Popover`, `Select`, `Combobox`, and
  `ErasedCombobox` overlays configured with `Transition::none()` from leaving behind a lingering
  exiting `{key}-scrim` ghost.
