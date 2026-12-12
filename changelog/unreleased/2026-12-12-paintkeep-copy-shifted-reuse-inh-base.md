---
title: Reuse recorded inherited base keys during PaintKeep shifted subtree replay
kind: perf
---

- `rune` (`PaintKeep`): reuse each shifted descendant's recorded `inh_base` in `copy_shifted` (computing only `inh_key_from_base`) even when the subtree contains clips, truncated labels, hover groups, or opacity layers—falling back to full `inh_keys_for` only when `has_sticky`, `snap_layer != 0`, a visible inner rounded clip mask moved, or compensated vertical scroll residuals changed non-uniformly (#6673).
- Normalize `group_rect`, `fade_origin`, and `paint_fade_origin` alongside horizontal containment origins in `inh_keys`'s `base_default` check so `inh_base` stays strictly invariant across default/non-default transitions.