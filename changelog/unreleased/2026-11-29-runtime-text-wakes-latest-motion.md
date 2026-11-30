- **A text used as a template keeps working after it takes new words.** `El::set_content` now
  drops the old string's isolates, inline boxes and anchors, so reusing a styled text no longer
  slices the new string at old byte offsets (a panic) or misplaces its inline children. A pill
  on text with `text_case` follows the cased bytes, and a handler's `Tx::wake_at` with an
  infinite, NaN or enormous deadline no longer panics (it never wakes, or waits a year).
  `Latest` survives a refused worker thread and a panicking key drop, and a `Scene` node
  inserted under a parent that was removed roots instead of aborting the app.
