//! Freshness checks ensuring committed precompiled `.psbc` blobs stay byte-identical to fresh
//! `psychoscript` compilations of `src/prelude.js` and the no-compiler smoke fixture.

#![cfg(feature = "compiler")]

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

#[test]
fn committed_prelude_psbc_matches_prelude_js() {
    let source = include_str!("prelude.js").replace("\r\n", "\n");
    let compiled = psychoscript::Runtime::make()
        .compile_module(&source, "=rune-psychoscript")
        .unwrap_or_else(|diag| panic!("compile prelude.js: {}", diag.message_lossy()));

    let full = compiled.to_bytes();
    let stripped = compiled.to_bytes_stripped();
    assert!(
        stripped.len() < full.len(),
        "stripped prelude ({}) must be smaller than full prelude ({})",
        stripped.len(),
        full.len()
    );
    assert_eq!(
        full.as_slice(),
        include_bytes!("prelude.psbc").as_slice(),
        "src/prelude.psbc is out of sync with src/prelude.js (or pinned psychoscript bytecode version)"
    );
    assert_eq!(
        stripped.as_slice(),
        include_bytes!("prelude_stripped.psbc").as_slice(),
        "src/prelude_stripped.psbc is out of sync with src/prelude.js (or pinned psychoscript bytecode version)"
    );
}

#[test]
fn committed_no_compiler_smoke_init_psbc_matches_source() {
    let source = NO_COMPILER_SMOKE_INIT.replace("\r\n", "\n");
    let compiled = psychoscript::Runtime::make()
        .compile_module(&source, "init.js")
        .unwrap_or_else(|diag| panic!("compile smoke init: {}", diag.message_lossy()));
    assert_eq!(
        compiled.to_bytes_stripped().as_slice(),
        include_bytes!("no_compiler_smoke_init.psbc").as_slice(),
        "src/no_compiler_smoke_init.psbc is out of sync with NO_COMPILER_SMOKE_INIT (or pinned psychoscript bytecode version)"
    );
}
