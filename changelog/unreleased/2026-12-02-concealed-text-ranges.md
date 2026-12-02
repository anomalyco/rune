- **Concealed byte ranges on text fields (`El::conceal`, `TextEdit::set_concealed`, `DisplayMap`).** Added
  per-frame `El::conceal(ranges)` on `text_input`, `TextInput`, and `TextArea` (plus
  `TextEdit::set_concealed` / `with_concealed` / `concealed` and bidirectional `DisplayMap` /
  `DisplaySpan`) to hide byte ranges (including whole-line folds with `\n`) from visual shaping,
  caret stops, pointer hit-testing, and AccessKit while keeping the full model intact in
  `TextEdit::text` for copy, cut, undo, and IME preedit shifting.
