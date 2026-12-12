- **Auto-height line widgets in multi-line text fields (`El::line_widget_auto`, `El::line_widget_with_height`, `LineWidgetHeight`).**
  Added `El::line_widget_auto(at, child)` and `El::line_widget_with_height(at, LineWidgetHeight, child)`
  alongside the existing fixed-height `El::line_widget(at, height, child)` to measure block widgets
  (such as live-preview Markdown tables or wrapped layouts) at the text field's current content
  width and reserve their exact laid-out height on the same frame. Following lines, carets,
  selection rectangles, pointer hit-testing, and scroll bounds update immediately and re-measure
  cleanly on width, live-size, scale, font, nested detached-widget, or child content changes.
