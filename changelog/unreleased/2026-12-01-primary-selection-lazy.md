- **Linux's primary selection is taken without building its text, and an app can offer its own
  (`Tx::offer_primary_selection`).** Selecting text (a drag, a double or triple click,
  Shift+arrows, Ctrl+A) now claims the primary selection with a key of what's selected and
  builds the text only when another app, or a middle click here, asks for it, from what is
  selected then: Ctrl+A over a long `virtual_rows` list builds no unmounted row until something
  pastes. `tx.offer_primary_selection(|state: &S| text)` offers a selection the app keeps
  itself (text drawn on a canvas, a document page), read the same way when asked for. On X11,
  and on Wayland compositors without `zwp_primary_selection_v1`, the fallback takes the text up
  front, so it is built once when the selection is taken.
