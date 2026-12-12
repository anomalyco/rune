- **Auto-height line widgets in multi-line text fields (`LineWidgetHeight`, `El::line_widget_auto`).**
  Extended `El::line_widget(at, height, child)` to accept `impl Into<LineWidgetHeight>` (`f32`
  converts to `LineWidgetHeight::Fixed` with full source compatibility) and added
  `El::line_widget_auto(at, child)` / `LineWidgetHeight::Auto` to measure block widgets (such as
  live-preview Markdown tables or wrapped layouts) at the text field's current content width and
  reserve their exact laid-out height on the same frame. Following lines, carets, selection
  rectangles, pointer hit-testing, and scroll bounds update immediately and re-measure cleanly on
  width, live-size, scale, font, or child content changes.