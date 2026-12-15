- **Type-erased `El` handlers, native menus, and public `PopupMenuRequest::submenu_open_path`.**
  - Added `SecretEditLens` (`El::on_secret_edit_handler`), `BackGestureHandler`
    (`El::on_back_gesture_handler`), and `PointerLockHandler` (`El::pointer_lock_handler`),
    delegating `El::on_secret_edit*`, `El::on_back_gesture`, and `El::pointer_lock` through the
    single-`Rc` erased setters while keeping `SecretInput` redaction sealed.
  - Added `Send + Sync` `MenuActionHandler`, `ErasedMenu`, `ErasedMenuItem`, and
    `ErasedMenuItemAction` with `MenuItem::{with_handler, about_with_handler, from_erased,
    erased_action, invoke_erased}`, `MenuItemAction::{call_erased, try_call_erased,
    to_tx_handler}`, `App::menu_item_erased`, `AppHandle::set_menu_erased`, erased standard Edit
    submenu builders (`standard_edit_action_with_handler`, `spelling_submenu_with_handler`,
    `substitutions_submenu_erased`), and `rune_kit::Menubar::{from_erased_menu_items,
    from_erased_menu_items_with_app_title}`.
  - Promoted `PopupMenuRequest::submenu_open_path()` from `#[doc(hidden)]` to a documented public
    API for custom in-window fallback menu renderers.