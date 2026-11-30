- **A script's `scroll` and `resize` gestures are bounded like `drag`'s.** Their `"dur"` must be
  finite and between 0 and 600 seconds, and they take at most 72,000 steps, so a `dur` of `1e300`
  is an error naming the gesture's field rather than an unbounded event list that runs out of
  memory.
