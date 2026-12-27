# React-hosted web island (`web-react-island`)

Demonstrates hosting multiple independent Rune panels inside an existing React page using Rune's
JavaScript-facing island API (`rune::web::register_json_island`, `mount_rune_island`,
`JsIslandHandle`, and `IslandHost::emit_value`) with no `serde` dependency and no app-specific
`wasm_bindgen` prop/event glue.

## Build for the browser

```sh
scripts/web-build.sh web-react-island --out examples/web-react-island/pkg --no-html
```

Import `RuneIsland.tsx` (and see `App.tsx`) in your Vite, Next.js, or React app. Passing a
container `<div>` with an explicit height lets Rune create a `100% x 100%` `<canvas>` per mount and
remove it on unmount, so React `<StrictMode>` mount/unmount/remount cycles remain safe.

For the reverse direction—rendering a React component into a Rune-laid-out `NativeView::named(name)`
slot—import `useRuneSlot` or `<RuneSlot>` from `useRuneSlot.tsx`, which reads `globalThis.rune.slot(name)`
and listens for bubbling `runeslotmount` / `runeslotunmount` events with `createPortal`.

## Standalone desktop preview

```sh
cargo run -p web-react-island
```
