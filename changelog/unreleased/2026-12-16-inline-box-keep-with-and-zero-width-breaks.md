- **`InlineBox::keep_with_next`, `InlineBox::keep_with_prev`, and zero-width break transparency.**
  Added `InlineBox::keep_with_next(bool)` and `InlineBox::keep_with_prev(bool)` so leading boxes
  (such as verse numbers) stay on the same line as the following word (including across an
  intervening space) and trailing boxes (such as footnote markers) stay with the preceding word
  across greedy, pretty, justified (`total_fit`), and `wrap_anywhere` layouts. Zero-width
  `InlineBox` slots are now break-transparent so placing a zero-width caret or popup anchor inside
  a word no longer introduces an artificial line break while preserving caret wrap affinity
  (`"alpha| beta"` vs `"alpha |beta"`).
