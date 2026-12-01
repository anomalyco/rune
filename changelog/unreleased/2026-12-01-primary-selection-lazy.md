- **Linux's primary selection no longer builds a long virtual list's unmounted rows when it's
  taken, and an app can offer its own (`Tx::offer_primary_selection`).** Selecting text (a drag,
  a double or triple click, Shift+arrows, Ctrl+A) claims the primary selection without handing
  its text over; the text goes to another app, or to a middle click here, when it asks. What's
  selected is read as it's selected, as before, so a paste gives that text after the selection
  collapsed, moved or was edited, unless it reaches rows a `virtual_rows` list hasn't built:
  that one is read when asked for, from what is selected then, so Ctrl+A over a long list builds
  no unmounted row until something pastes. `tx.offer_primary_selection(|state: &S| text)` offers
  a selection the app keeps itself (text drawn on a canvas, a document page), read when asked
  for. On X11, and on Wayland compositors without `zwp_primary_selection_v1`, the fallback takes
  the text up front, once when the selection is taken. A request for a selection whose window
  has closed gets no text instead of leaving the asking app waiting.
