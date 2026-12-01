- **`Tx::keep_on_screen` holds a fold's header when a `stick_bottom` viewport starts pinned.**
  Opening a `fold_glide` row from rest at a pinned end now unpins the viewport and holds an
  explicitly kept header or earlier row in place instead of dropping the keep to ride up from the
  end, including in `virtual_rows` lists, late `fold_glide` rows, and nested or wrapped growth
  stacks. Opening a fold without `keep_on_screen` continues to ride up from the pinned end.
