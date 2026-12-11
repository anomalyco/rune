//! Build-time `.psbc` precompilation of `src/prelude.js` so runtime VM boot never requires the
//! JavaScript compiler (`feature = "compiler"` / `oxc_*`).

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

/// Minimal CommonJS module precompiled only when `feature = "compiler"` is disabled, for
/// `#[cfg(all(test, not(feature = "compiler")))]` unit tests (`0` bytes in non-test builds).
const NO_COMPILER_SMOKE_INIT: &str = r#"return (function(require, module, exports) {
const ui = require("@rune/ui");
module.exports = {
    check() {
        const c = new AbortController();
        const before = c.signal.aborted;
        c.abort("done");
        return {
            sum: 20 + 22,
            hasTask: typeof task === "object" && typeof task.spawn === "function",
            hasTimeout: typeof setTimeout === "function",
            initCleared: typeof __rune_prelude_init === "undefined",
            abortBefore: before,
            abortAfter: c.signal.aborted,
            abortReason: c.signal.reason,
            normalized: "e\u0301".normalize("NFC"),
        };
    },
    render() {
        return ui.col({ w: 200, h: 60 }, [
            ui.row({ key: "no-compiler-row", w: 120, h: 32 }, [
                ui.text("precompiled"),
            ]),
        ]);
    },
};
});"#;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=src/prelude.js");

    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR not set"));
    let compiler_enabled = std::env::var_os("CARGO_FEATURE_COMPILER").is_some();

    if std::env::var_os("CARGO_FEATURE_RUNTIME").is_some() {
        let manifest_dir = PathBuf::from(
            std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"),
        );
        let prelude_path = manifest_dir.join("src").join("prelude.js");
        let source = std::fs::read_to_string(&prelude_path).unwrap_or_else(|err| {
            panic!("failed to read {}: {err}", prelude_path.display());
        });
        let compiled = psychoscript::Runtime::make()
            .compile_module(&source, "=rune-psychoscript")
            .unwrap_or_else(|diag| {
                panic!(
                    "failed to precompile src/prelude.js: {}",
                    diag.message_lossy()
                );
            });
        let bytes = if compiler_enabled {
            compiled.to_bytes()
        } else {
            compiled.to_bytes_stripped()
        };
        write_if_changed(&out_dir.join("prelude.psbc"), &bytes);
    }

    if !compiler_enabled {
        let compiled = psychoscript::Runtime::make()
            .compile_module(NO_COMPILER_SMOKE_INIT, "init.js")
            .unwrap_or_else(|diag| {
                panic!(
                    "failed to precompile no_compiler_smoke_init: {}",
                    diag.message_lossy()
                );
            });
        write_if_changed(
            &out_dir.join("no_compiler_smoke_init.psbc"),
            &compiled.to_bytes_stripped(),
        );
    }
}

fn write_if_changed(path: &Path, bytes: &[u8]) {
    if std::fs::read(path).ok().as_deref() == Some(bytes) {
        return;
    }
    std::fs::write(path, bytes).unwrap_or_else(|err| {
        panic!("failed to write {}: {err}", path.display());
    });
}
