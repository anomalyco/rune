- **Linux global menu bar export (`com.canonical.dbusmenu`).** Named top-level menus
  (`MenuItem::menu`, `AppHandle::set_menu`) now export on Linux (with the `dbus` feature) over
  `com.canonical.dbusmenu` v3 on the session bus and announce to desktop global menu hosts via
  Wayland `org_kde_kwin_appmenu` (KDE Plasma) and X11 `_KDE_NET_WM_APPMENU_*` /
  `com.canonical.AppMenu.Registrar`. `Cx::has_native_menubar()` reports `true` only while a
  non-empty menu is served, announced, and `com.canonical.AppMenu.Registrar` is currently owned
  on the session bus, flipping dynamically when a global menu panel widget is added or removed so
  desktops without a global menu panel keep in-window fallback bars (`rune_kit::native_menu_bar`).