- **On Wayland, portal file dialogs are children of the window that opened them.** A window
  exports its toplevel through xdg-foreign (`zxdg_exporter_v2`) when it's first focused, and
  `open_file`, `open_files`, `save_file`, `pick_folder` and the `pick_*` dialogs pass
  `wayland:<handle>` as the portal's `parent_window`, as X11 windows already passed theirs. The
  compositor keeps the chooser above its window and modal to it; before, it opened without a
  parent, and a click on the window put it behind. Compositors without `zxdg_exporter_v2` open
  dialogs as before.
