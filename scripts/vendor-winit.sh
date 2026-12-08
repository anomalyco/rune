#!/usr/bin/env bash
# Re-makes vendor/winit: the winit crate exactly as published on crates.io at <version>, plus
# vendor/winit.patch (Windows: a new window isn't added to the taskbar list it is already on, which
# cost every window CoInitializeEx and a TaskbarList COM object, about 7,800 µs and nine shell
# DLLs on its UI thread before its first frame; and a window given a position is made there, at
# its display's scale, not moved there and resized; and a new window's system menu, whose Close
# is already enabled, isn't copied for the window just to enable it again; and a window is made
# with the minimize and maximize boxes it asks for, not given them by a second style change; and winit's own
# helper window is cloaked, so screen readers and window pickers don't meet it; and Windows system DLLs
# load via `LoadLibraryExA` with `LOAD_LIBRARY_SEARCH_SYSTEM32`; and on macOS the input method reads the app's text around its selection, to convert it again, its marked text's clauses reach the app, beside `Ime::Preedit`, through `platform::macos::{set_ime_text, take_ime_clauses, take_ime_replacement}`, and `WinitView` clears `marked_text` immediately inside `insertText:replacementRange:` and delegates IME key-down transitions to `platform_impl::macos_ime::MacosIme` so a follow-up `insertText:` or non-`noop:` `doCommandBySelector:` in the same `keyDown:` forwards the triggering key without disturbing CJK commits that consume the key, guards input-source-change IME disabling with `!self.hasMarkedText()` so active marked-text conversions commit before IME disables, commits direct `insertText:replacementRange:` calls outside `keyDown:` (Emoji & Symbols picker, dictation) via `InsertTextAction::CommitDirect`, and honors `replacement_range` in `insert_text`; and
# `platform::wayland::WindowExtWayland::content_corner_radius` says what radius a Wayland client-side frame
# leaves the window's content's bottom corners at, 0 when it draws none or draws it square; and
# `platform::wayland::ActiveEventLoopExtWayland::reap_closed_wayland_windows` drops closed Wayland `WindowState`s immediately (also called in `EventLoop::run_on_demand` before its final roundtrip); and
# `platform::wayland::ActiveEventLoopExtWayland::set_wake_on_wayland_read` opts into waking from
# `ControlFlow::Wait` on any successful Wayland display read so foreign queues such as layer-shell
# overlays dispatch without background reader threads; and Windows `handle_os_dragging` packs signed
# screen coordinates by value into `WM_NCLBUTTONDOWN`'s `LPARAM`, skips the dummy `WM_MOUSEMOVE(0, 0)`
# during programmatic drags, and clears `state.dragging` if `DefWindowProcW` exits without
# `WM_EXITSIZEMOVE`; and Wayland `set_window_icon` sets the window's icon through `xdg-toplevel-icon-v1`,
# backported from rust-windowing/winit#4288; and `WindowExtWayland::wayland_wm_state` + configure
# wake on decoration/capability changes, `WindowExtX11::take_wm_state_changed` on `PropertyNotify`,
# and Wayland `current_monitor` skipping destroyed outputs + deduplicating `WinitState.monitors` (`new_output` upsert / `output_destroyed` `retain`) + waking `AboutToWait` on output changes; and Wayland `SeatHandler` keeping `zwp_text_input_v3` alive across `remove_capability` and detaching/destroying it only in `remove_seat`; and Wayland `WlKeyboard` only arming and continuing key repeat while a live winit window holds keyboard focus (clearing focus/repeat on foreign-surface `Enter`, absent-window `Leave`, and closed/missing windows in the repeat timer); and macOS `WinitView::swipeWithEvent:` delivering horizontal swipes (`NSEventTypeSwipe`, `deltaX > 0` = Back, `deltaX < 0` = Forward, on `NSEventPhaseNone` or `NSEventPhaseEnded`) as `MouseButton::Back` / `Forward` press+release pairs; and Windows `set_fullscreen` updates styles (clearing `WS_EX_*EDGE` flags) and bounds atomically in one synchronous `SetWindowPos(..., SWP_FRAMECHANGED)` before `ITaskbarList2::MarkFullscreenWindow`, while borderless `WM_NCCALCSIZE` leaves fullscreen rects uninset; and X11 `EventProcessor`/`EventLoop` drains queued `ImeRequest`s before `XFilterEvent` and after `Resumed`/`RedrawRequested`/`AboutToWait`, while X11 `Ime` tracks focused windows so recreating an XIC on `set_ime_allowed` or IM restart restores `XSetICFocus`, preserves the spot, and flushes Xlib immediately; and Wayland binds `zwp_pointer_gestures_v1` (`get_pinch_gesture`) to emit `WindowEvent::PinchGesture` (converting cumulative `scale` to `scale / prev_scale - 1.0`) and `WindowEvent::RotationGesture` (negating CW degrees to CCW); and Windows matches `WM_{L,R,M,X}BUTTONDBLCLK` alongside `WM_{L,R,M,X}BUTTONDOWN` so `CS_DBLCLKS` never drops press events or mouse capture; and macOS `ApplicationDelegate::did_finish_launching` skips both `window_activation_hack` and `activateIgnoringOtherApps:` when `with_activate_ignoring_other_apps(false)` is set; and Wayland `wp_pointer_warp_v1` in `WindowState::set_cursor_position` warping pointers over the surface when not locked while preserving `zwp_locked_pointer_v1` position hints; and macOS `WinitView::inputContext` / `LazyInputContext` returning `nil` until IME is allowed (or marked text is active), guarding `keyDown:`'s `current_input_source` read behind `is_ime_enabled()`, and activating/deactivating the context in `set_ime_allowed`; and X11 `Dnd::parse_data` falling back to decoded paths when `canonicalize` fails while keeping valid local `file://` entries alongside non-file/foreign-host siblings, and `XdndDrop`/`XdndPosition` reporting `DndState::Rejected` (`accepted = 0`, `None`) via `Dnd::finish_state`/`Dnd::status_state` whenever zero paths resolve or selection data never arrived; and X11 probing XSync >= 3.0 to create `_NET_WM_SYNC_REQUEST_COUNTER`, advertise `_NET_WM_SYNC_REQUEST` in `WM_PROTOCOLS`, pair sync requests with `ConfigureNotify`, expose `WindowExtX11::ack_sync_request` for post-present counter updates with an end-of-turn safety net, and destroy the counter on drop; and macOS `WinitView::acceptsFirstMouse:` recording accepted mouse-down events for `platform::macos::current_event_is_first_mouse`; and Windows dispatching `Alt+F4` (`WM_SYSKEYDOWN` + `VK_F4`) as `WindowEvent::KeyboardInput` while skipping `DefWindowProcW` for it so Rune can offer `KeyFallback::Close` to focused elements and close only when unhandled; and Wayland `WindowState::configure` / `WinitState::configure` emitting ordered `WindowEvent::Occluded` transitions on `xdg_toplevel` v6+ `XdgWindowState::SUSPENDED` changes without spurious events on focus/resize or `xdg-shell` < v6).
# Run it when winit is bumped, then build: a patch
# that no longer applies fails here, and the change goes back in by hand. If upstream winit takes
# the change, delete vendor/winit and its `[patch.crates-io]` entry instead.
# Usage: scripts/vendor-winit.sh <version>     e.g. scripts/vendor-winit.sh 0.30.13
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
version="${1:?usage: scripts/vendor-winit.sh <version>}"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
curl -fsSL "https://static.crates.io/crates/winit/winit-$version.crate" -o "$tmp/crate.tar.gz"
tar -xzf "$tmp/crate.tar.gz" -C "$tmp"
rm -rf vendor/winit
mv "$tmp/winit-$version" vendor/winit
git apply --directory=vendor/winit vendor/winit.patch
echo "vendor/winit: winit $version + vendor/winit.patch"
