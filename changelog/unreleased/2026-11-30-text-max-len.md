- **`El::max_len`: a text field keeps a character limit itself.** As HTML's `maxlength`, typing
  past it does nothing, and a paste, an input method's commit or an app's `TextEdit::insert` is
  cut to fit, at a grapheme's edge (characters count as Unicode scalar values, as PDF's `MaxLen`
  does). A composition shows in full while it's composed; only what's committed is cut. A rich
  paste into a limited field takes the plain text. Text the app sets longer stays, only kept from
  growing. `TextEdit::max_len` reads it; the runtime mirrors it onto the app's `TextEdit` as it
  does `single_line`.
