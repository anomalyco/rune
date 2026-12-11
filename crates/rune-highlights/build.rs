//! Translates `vendor/highlights.wasm` to Rust (`$OUT_DIR/highlights.rs`), which `src/lib.rs`
//! includes on non-browser targets. On browser `wasm32-unknown-unknown`, emits an empty stub so
//! the browser executes `vendor/highlights.wasm` natively via `src/wasm_host.rs`. See
//! `codegen/translate.rs`.

#[path = "codegen/translate.rs"]
mod translate;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=vendor/highlights.wasm");
    println!("cargo:rerun-if-changed=codegen/translate.rs");
    let out = std::path::PathBuf::from(
        std::env::var_os("OUT_DIR").unwrap_or_else(|| panic!("OUT_DIR is unset")),
    );
    let is_browser_wasm = std::env::var_os("CARGO_CFG_TARGET_ARCH").as_deref()
        == Some(std::ffi::OsStr::new("wasm32"))
        && std::env::var_os("CARGO_CFG_TARGET_OS").as_deref()
            == Some(std::ffi::OsStr::new("unknown"));
    if is_browser_wasm {
        std::fs::write(
            out.join("highlights.rs"),
            "// Browser wasm32-unknown-unknown executes vendor/highlights.wasm via src/wasm_host.rs.\n",
        )
        .unwrap_or_else(|e| panic!("highlights.rs: {e}"));
        return;
    }
    let wasm = std::fs::read("vendor/highlights.wasm")
        .unwrap_or_else(|e| panic!("vendor/highlights.wasm: {e}"));
    let rust =
        translate::translate(&wasm).unwrap_or_else(|e| panic!("vendor/highlights.wasm: {e}"));
    std::fs::write(out.join("highlights.rs"), rust)
        .unwrap_or_else(|e| panic!("highlights.rs: {e}"));
}
