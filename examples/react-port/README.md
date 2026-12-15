# React-to-Rune port (`react-port`)

Side-by-side item inbox comparing a React component ([`react/App.tsx`](react/App.tsx)) with its idiomatic Rune port ([`src/lib.rs`](src/lib.rs)) and Testing Library-style headless tests ([`tests/port.rs`](tests/port.rs)).

See [`../../REACT.md`](../../REACT.md) for the full concept map and footgun checklist.

## Mapping `react/App.tsx` to `src/lib.rs`

| React (`react/App.tsx`) | Rune (`src/lib.rs`) |
| --- | --- |
| `useState` (`load`, `query`, `selectedId`, `modalOpen`, `draftTitle`, `formError`) | Fields on `State` (`load`, `filter: TextEdit`, `selected`, `modal_open`, `draft_title: TextEdit`, `form_error`) |
| `useEffect` async fetch + `cancelled` flag | `App::on_ready` triggers `State::begin_load` -> `rune::Latest<Result<Vec<Item>, String>>` + `AppSpec::poll` (`take()` returns `false` at rest) |
| `React.memo(InboxRow)` | `rune::memo(format!("row-{id}"), (..), \|\| ..)` capturing stable `item.id` (never a `Vec` index) |
| Controlled `<input value={query} onChange={..} />` | `text_input(&s.filter, ..).on_edit(\|s: &mut State\| &mut s.filter)` |
| `<div role="listbox" onKeyDown={handleListKeyDown}>` | `col().role("listbox").focus_group().focus_follows()` with focusable `role("option")` rows and `.focus_selected(is_selected)` |
| Icon button with `title="Reload inbox"` | Vector `Shape` icon (`canvas(..)` — avoids web symbol-glyph fallback boxes) with `.label("Reload inbox").help("Reload inbox")` |
| `deleteSelected` + `rowRefs.current.get(id)?.focus()` | `State::delete_selected` calls `tx.focus(format!("item-{next_id}"), true)` (or `"filter"` when empty) and `tx.announce(..)` |
| `<div role="dialog" aria-modal="true">` + Escape + `newBtnRef.current?.focus()` | `.role("dialog").labelled_by("modal-title").modal_tx(true, close_modal).on_escape(close_modal).focus_return("new-item")` + `.autofocus()` on title input |
| `aria-invalid` + `aria-live="assertive"` validation | `.invalid(has_error).described_by("draft-title-error")` + `tx.announce("Title is required", LiveRegion::Assertive)` |
| Storybook stories | `AppSpec::scenes` (`loading`, `loaded`, `error`, `modal`) |
| Jest + Testing Library | [`tests/port.rs`](tests/port.rs) driving `App::headless_runtime_with_on_ready` and asserting on `Runtime::accessibility_json` |

## Commands

Run from the repository root:

```sh
# Launch the interactive window
cargo run -p react-port

# Render headless scenes to PNG
cargo run -p react-port -- --scene loading --snap target/react-port-loading.png
cargo run -p react-port -- --scene loaded  --snap target/react-port-loaded.png
cargo run -p react-port -- --scene error   --snap target/react-port-error.png
cargo run -p react-port -- --scene modal   --snap target/react-port-modal.png

# Inspect the element & accessibility tree headlessly
cargo run -p react-port -- --scene modal --tree target/react-port-modal.json

# Run the headless Testing Library-style integration suite
cargo test -p react-port
```