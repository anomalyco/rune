- **A script's times and the agent tooling's writes are bounded and reported instead of panicking.**
  A `--script` or `--window-script` event's `t`, `wait_s`, `hold`, `gap`, `every` and `hover` must
  be between 0 seconds and a day, so a finite but enormous value such as `1e300` is an error naming
  the field rather than an event time no clock can hold; a `drag`'s `"dur"` is at most 600 seconds
  and its steps at most 72,000, where a longer one built an unbounded event list and ran out of
  memory. `--strip --crop x,y,w,h` checks each rect into the frame (finite, non-negative, non-empty,
  inside its edges) and reports one that is not, rather than saturating `u32` and wrapping the tile
  arithmetic or hitting a bare `assert!`; the strip's sizes and pixel offsets are checked too.
  `--hot` snapshots, its park file and `RUNE_FRAME_LOG` report a failed write (a full disk, a
  removed folder) and keep the live session or profiling run going.
