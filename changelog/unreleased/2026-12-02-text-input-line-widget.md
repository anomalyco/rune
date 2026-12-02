- **Block widgets in multi-line text fields (`El::line_widget`).** Added
  `El::line_widget(at, height, child)` to reserve a full-width display-only vertical gap of
  `height` points immediately below the visual line holding UTF-8 byte offset `at` of a
  `text_input` and lay out and paint `child` inside that gap (for images, diagrams, tables, or
  interactive controls in live-preview editors). Subsequent lines, carets, selection rectangles,
  and hit-testing shift down cleanly across single-line and wrapped paragraphs, pointer presses
  inside the gap reach `child` instead of moving the caret, Up/Down arrow navigation skips across
  the gap, and widget offsets track concealed ranges and active IME preedits.
