# Vendored Highlights

- `highlights.wasm`: `dist/highlights.wasm` from the npm package `@pierre/highlights` 0.7.0, unchanged. SHA-256 `522209e3b15305ec34483a671a7b6771f3597460aff473048b64dd7377f0c4d4`.
- `LICENSE.md`: that package's license, Apache-2.0.

`codegen/translate.rs` translates the module offline into `src/generated_highlights.rs.inc` (see the header comment there for the regeneration command); `src/langs.rs` copies the package's `languages.js` (names and aliases) and `token-types.js` (Zed capture names). To update, replace `highlights.wasm`, regenerate `src/generated_highlights.rs.inc`, update `src/langs.rs`, and verify `Lang`, `Token`, and the browser `wasm_host`/`web.js` ABI checks.
