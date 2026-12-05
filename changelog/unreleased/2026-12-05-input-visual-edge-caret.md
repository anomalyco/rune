- **Synchronous affinity-aware visual-line queries for text inputs (`Tx::input_visual_line`, `Tx::input_at_visual_edge`).**
  Added `Tx::input_visual_line(key)` and `Tx::input_at_visual_edge(key, top)` (plus matching
  `Runtime::input_visual_line`, `Runtime::input_at_visual_edge`, `TextFlow::visual_line`, and
  `TextFlow::at_visual_edge`) so `El::on_input_key` and key preview/capture handlers can check
  whether the focused caret sits on the first or last visual line before `Up`/`Down` is consumed,
  distinguishing `Affinity::Upstream` and `Affinity::Downstream` at soft-wrap boundaries.