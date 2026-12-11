//! Tests for build-time `.psbc` module precompilation ([`precompile_module`]) and runtime
//! `.psbc` loading on [`Sources`] / [`Compiled`].

#[cfg(feature = "runtime")]
use rune::{Cx, Env, Runtime};

#[cfg(feature = "runtime")]
use crate::{Data, Script, ScriptOptions};
use crate::{ErrorKind, Sources};
#[cfg(feature = "compiler")]
use crate::{precompile_module, precompile_module_stripped};

#[cfg(not(feature = "compiler"))]
const SMOKE_INIT_PSBC: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/no_compiler_smoke_init.psbc"));

#[test]
#[cfg(feature = "compiler")]
fn psbc_precompile_and_compile_work_without_runtime() {
    let ts = "export function add(a: number, b: number): number { return a + b; }";
    let jsx = "export default function Box() { return <row><text>ok</text></row>; }";
    let init = "const { add } = require('./math'); module.exports = { sum: () => add(1, 2) };";

    let psbc_ts = precompile_module(".\\math.ts", ts).expect("precompile math.ts");
    let psbc_jsx = precompile_module("./box.jsx", jsx).expect("precompile box.jsx");
    let psbc_init = precompile_module("init.js", init).expect("precompile init.js");

    let sources = Sources::new()
        .with("math.ts", ts)
        .with("box.jsx", jsx)
        .with("init.js", init)
        .with_psbc("math.ts", psbc_ts)
        .with_psbc("box.jsx", psbc_jsx)
        .with_psbc("init.js", psbc_init);

    let compiled = sources.compile().expect("compile psbc");
    assert_eq!(compiled.compiled_module_count(), 3);
    assert!(compiled.with_entry("box.jsx").is_ok());

    let par = sources.compile_parallel().expect("compile_parallel psbc");
    assert_eq!(par.compiled_module_count(), 3);

    let lazy = sources.compile_lazy().expect("compile_lazy psbc");
    assert_eq!(lazy.compiled_module_count(), 1);

    let stripped_ts = precompile_module_stripped(".\\math.ts", ts).expect("precompile stripped");
    let decoded_stripped =
        psychoscript::CompiledModule::from_bytes(&stripped_ts).expect("decode stripped");
    assert!(decoded_stripped.is_source_stripped());
    assert!(decoded_stripped.code().is_empty());
    assert_eq!(decoded_stripped.name(), "math.ts");

    let err = precompile_module("data.json", "{}").expect_err("json must be rejected");
    assert_eq!(err.kind, ErrorKind::Syntax);
    let err =
        precompile_module_stripped("data.json", "{}").expect_err("stripped json must be rejected");
    assert_eq!(err.kind, ErrorKind::Syntax);

    let corrupt = Sources::new().with_psbc("init.js", b"corrupt".as_slice());
    let err = corrupt.compile().expect_err("corrupt psbc-only must fail");
    assert_eq!(err.kind, ErrorKind::Syntax);
}

#[test]
#[cfg(all(feature = "runtime", feature = "compiler"))]
fn psbc_roundtrip_cjs_esm_ts_jsx_tsx_and_multifile_require() {
    let math_ts = r#"
export interface Pair {
    readonly a: number;
    readonly b: number;
}

export function addPair(p: Pair): number {
    return (p.a as number) + (p.b satisfies number);
}
"#;
    let label_jsx = r#"
export default function Label({ text }) {
    return <row key="lbl" w={160} h={32}><text key="lbl-text">{text}</text></row>;
}
"#;
    let badge_tsx = r#"
import Label from "./label.jsx";
import { addPair, type Pair } from "../lib/math.ts";

interface BadgeProps {
    pair: Pair;
}

export function Badge({ pair }: BadgeProps) {
    const total: number = addPair(pair);
    return (
        <col w={200} h={60}>
            <Label text={`total=${total}`} />
        </col>
    );
}
"#;
    let init_js = r#"
const { Badge } = require("./views/badge");
const cfg = require("./cfg.json");

function describe(x) {
    return `val:${x}`;
}

module.exports = {
    render() {
        return Badge({ pair: { a: cfg.a, b: cfg.b } });
    },
    sum() {
        const { addPair } = require("@self/lib/math");
        return addPair({ a: cfg.a, b: cfg.b });
    },
    fnSource() {
        return describe.toString();
    },
};
"#;

    // Precompile with mixed relative/Windows path separators to verify normalization parity.
    let psbc_math = precompile_module(".\\lib\\math.ts", math_ts).expect("precompile math.ts");
    let psbc_label =
        precompile_module("./views/label.jsx", label_jsx).expect("precompile label.jsx");
    let psbc_badge = precompile_module("views/badge.tsx", badge_tsx).expect("precompile badge.tsx");
    let psbc_init = precompile_module("init.js", init_js).expect("precompile init.js");

    let source_only = Sources::new()
        .with("lib/math.ts", math_ts)
        .with("views/label.jsx", label_jsx)
        .with("views/badge.tsx", badge_tsx)
        .with("init.js", init_js)
        .with("cfg.json", r#"{"a": 19, "b": 23}"#);

    let with_psbc = source_only
        .clone()
        .with_psbc("lib/math.ts", psbc_math)
        .with_psbc("views/label.jsx", psbc_label)
        .with_psbc("views/badge.tsx", psbc_badge)
        .with_psbc("init.js", psbc_init);

    assert!(with_psbc.psbc("init.js").is_some());
    assert!(with_psbc.psbc("cfg.json").is_none());

    let compiled_src = source_only.compile().expect("compile source");
    let compiled_psbc = with_psbc.compile().expect("compile psbc");
    assert_eq!(compiled_psbc.compiled_module_count(), 4);
    assert!(compiled_psbc.has_source("views/badge.tsx"));
    assert_eq!(
        compiled_psbc.source_text("views/badge.tsx"),
        Some(badge_tsx)
    );

    let script_src =
        Script::with_compiled("rt_src", source_only, compiled_src, ScriptOptions::new());
    let script_psbc =
        Script::with_compiled("rt_psbc", with_psbc, compiled_psbc, ScriptOptions::new());
    assert!(
        script_src.error().is_none(),
        "src: {:?}",
        script_src.error()
    );
    assert!(
        script_psbc.error().is_none(),
        "psbc: {:?}",
        script_psbc.error()
    );

    assert_eq!(script_psbc.query("sum", []).expect("sum"), Data::from(42));
    assert_eq!(
        script_psbc.query("fnSource", []).expect("fnSource psbc"),
        script_src.query("fnSource", []).expect("fnSource src"),
        "Function.prototype.toString must match source compilation identically"
    );

    // Render the JSX/TSX tree inside a headless Rune runtime.
    let mut rt = Runtime::new(
        script_psbc,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (240.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.find("lbl").is_some(),
        "TSX/JSX rendered row must lay out"
    );
    assert!(
        rt.state.error().is_none(),
        "render error: {:?}",
        rt.state.error()
    );
}

#[test]
#[cfg(all(feature = "runtime", feature = "compiler"))]
fn psbc_stack_traces_match_source_compilation_line_and_column() {
    let helper_ts = r#"export interface Config {
    readonly factor: number;
}

export function boom(cfg: Config): number {
    const scaled: number = cfg.factor * 2;
    if (scaled > 0) {
        throw new Error("ts-boom");
    }
    return scaled;
}
"#;
    let init_tsx = r#"import { boom } from "./lib/helper.ts";

function trigger(): number {
    return boom({ factor: 7 });
}

export default {
    run(): string {
        try {
            trigger();
            return "no-error";
        } catch (e: unknown) {
            return String((e as Error).stack || e);
        }
    },
    throwDirect(): number {
        return trigger();
    },
};
"#;

    let psbc_helper = precompile_module("lib/helper.ts", helper_ts).expect("precompile helper.ts");
    let psbc_init = precompile_module("init.tsx", init_tsx).expect("precompile init.tsx");

    let src_only = Sources::new()
        .with("lib/helper.ts", helper_ts)
        .with("init.tsx", init_tsx);
    let psbc_sources = src_only
        .clone()
        .with_psbc("lib/helper.ts", psbc_helper)
        .with_psbc("init.tsx", psbc_init);

    let s_src = Script::new("stack_src", src_only);
    let s_psbc = Script::new("stack_psbc", psbc_sources);

    let stack_src = s_src.query("run", []).expect("stack src");
    let stack_psbc = s_psbc.query("run", []).expect("stack psbc");
    assert_eq!(
        stack_psbc, stack_src,
        "caught Error.stack must match 100% identically between source and .psbc"
    );
    let stack_str = stack_psbc.as_str().expect("stack string");
    assert!(
        stack_str.contains("lib/helper.ts:8:"),
        "expected lib/helper.ts:8 in stack trace, got: {stack_str}"
    );
    assert!(
        stack_str.contains("init.tsx:4:"),
        "expected init.tsx:4 in stack trace, got: {stack_str}"
    );

    let err_src = s_src.query("throwDirect", []).expect_err("throwDirect src");
    let err_psbc = s_psbc
        .query("throwDirect", [])
        .expect_err("throwDirect psbc");
    assert_eq!(
        err_psbc, err_src,
        "uncaught ScriptError must match 100% identically between source and .psbc"
    );
}

#[test]
#[cfg(all(feature = "runtime", feature = "compiler"))]
fn psbc_two_half_with_entry_compile_lazy_and_compile_parallel() {
    let app_js = r#"
const shared = require("./shared");
module.exports = { who() { return shared.id + ":app"; } };
"#;
    let init_js = r#"
const shared = require("./shared");
const ui = require("./ui_helper");
module.exports = { who() { return shared.id + ":" + ui.part; } };
"#;
    let shared_js = r#"module.exports = { id: "psbc" };"#;
    let ui_helper_js = r#"module.exports = { part: "win" };"#;
    let unused_js = r#"module.exports = { untouched: true };"#;

    let mut sources = Sources::new()
        .with("app.js", app_js)
        .with("init.js", init_js)
        .with("shared.js", shared_js)
        .with("ui_helper.js", ui_helper_js)
        .with("unused.js", unused_js)
        .with_psbc("app.js", precompile_module("app.js", app_js).expect("app"))
        .with_psbc(
            "init.js",
            precompile_module("init.js", init_js).expect("init"),
        )
        .with_psbc(
            "shared.js",
            precompile_module("shared.js", shared_js).expect("shared"),
        )
        .with_psbc(
            "ui_helper.js",
            precompile_module("ui_helper.js", ui_helper_js).expect("ui_helper"),
        )
        .with_psbc(
            "unused.js",
            precompile_module("unused.js", unused_js).expect("unused"),
        );

    for i in 0..10 {
        let name = format!("extra_{i:02}.js");
        let code = format!("module.exports = {{ n: {i} }};");
        let bytes = precompile_module(&name, &code).expect("precompile extra");
        sources.insert(&name, code);
        sources.insert_psbc(&name, bytes);
    }

    // 1. Lazy decode + two-half sharing via Compiled::with_entry.
    let lazy_app = sources
        .clone()
        .entry("app.js")
        .compile_lazy()
        .expect("compile_lazy");
    assert_eq!(lazy_app.compiled_module_count(), 1);

    let app_script = Script::with_compiled(
        "psbc_half@app",
        sources.clone(),
        lazy_app.clone(),
        ScriptOptions::new().with_ui(false),
    );
    assert_eq!(
        app_script.query("who", []).expect("app who"),
        Data::from("psbc:app")
    );
    // Only app.js and shared.js were decoded!
    assert_eq!(lazy_app.compiled_module_count(), 2);

    let lazy_win = lazy_app.with_entry("init.js").expect("with_entry init.js");
    assert_eq!(lazy_app.compiled_module_count(), 3);

    let win_script = Script::with_compiled(
        "psbc_half",
        sources.clone(),
        lazy_win,
        ScriptOptions::new().with_ui(false),
    );
    assert_eq!(
        win_script.query("who", []).expect("win who"),
        Data::from("psbc:win")
    );
    // Still only 4 modules decoded (app, shared, init, ui_helper); unused + extra_* untouched!
    assert_eq!(lazy_app.compiled_module_count(), 4);

    // 2. Parallel decode across all 15 modules.
    let par = sources.compile_parallel().expect("compile_parallel");
    assert_eq!(par.compiled_module_count(), 15);
    let par_app = par.with_entry("app.js").expect("par with_entry");
    let par_script = Script::with_compiled(
        "psbc_par@app",
        sources.clone(),
        par_app,
        ScriptOptions::new().with_ui(false),
    );
    assert_eq!(
        par_script.query("who", []).expect("par who"),
        Data::from("psbc:app")
    );

    // 3. Incremental compile_from / compile_parallel_from reuses unchanged `.psbc` slots and
    //    invalidates overwritten files cleanly (clearing stale `.psbc` when `.with()` replaces source).
    let edited = sources.with("shared.js", r#"module.exports = { id: "edited" };"#);
    assert!(
        edited.psbc("shared.js").is_none(),
        "replacing source via Sources::with must clear stale .psbc bytes"
    );
    let inc = edited
        .compile_parallel_from(&par)
        .expect("compile_parallel_from");
    let inc_script =
        Script::with_compiled("psbc_inc", edited, inc, ScriptOptions::new().with_ui(false));
    assert_eq!(
        inc_script.query("who", []).expect("inc who"),
        Data::from("edited:win")
    );
}

#[test]
#[cfg(all(feature = "runtime", feature = "compiler"))]
fn psbc_corrupted_wrong_version_and_wrong_path_fall_back_to_source() {
    let init_src = r#"
const helper = require("./helper");
const other = require("./other");
module.exports = { total() { return helper.n + other.n; } };
"#;
    let helper_src = r#"module.exports = { n: 10 };"#;
    let other_src = r#"module.exports = { n: 32 };"#;

    let valid_init = precompile_module("init.js", init_src).expect("precompile init");
    let valid_helper = precompile_module("helper.js", helper_src).expect("precompile helper");

    // 1. Wrong version in header (bytes 4..8 hold u32 LE format version).
    let mut wrong_version = valid_init.clone();
    wrong_version[4] = wrong_version[4].wrapping_add(1);

    // 2. Bit-flipped payload checksum mismatch.
    let mut bit_flipped = valid_helper.clone();
    if let Some(last) = bit_flipped.last_mut() {
        *last ^= 0x55;
    }

    // 3. Valid `.psbc` compiled for a DIFFERENT module path ("wrong_name.js" attached to "other.js").
    let wrong_path_psbc =
        precompile_module("wrong_name.js", r#"module.exports = { n: 999 };"#).expect("wrong path");

    // Static &'static [u8] garbage bytes also fall back cleanly.
    const GARBAGE: &[u8] = b"not-valid-psbc";

    let sources = Sources::new()
        .with("init.js", init_src)
        .with("helper.js", helper_src)
        .with("other.js", other_src)
        .with_psbc("init.js", wrong_version)
        .with_psbc("helper.js", bit_flipped)
        .with_psbc("other.js", wrong_path_psbc);

    // Works across eager compile, parallel compile, and lazy compile!
    for compiled in [
        sources.compile().expect("eager fallback"),
        sources.compile_parallel().expect("parallel fallback"),
        sources.compile_lazy().expect("lazy fallback"),
    ] {
        let script = Script::with_compiled(
            "fallback",
            sources.clone(),
            compiled,
            ScriptOptions::new().with_ui(false),
        );
        assert!(script.error().is_none(), "error: {:?}", script.error());
        assert_eq!(script.query("total", []).expect("total"), Data::from(42));
    }

    // Static slice garbage bytes alongside valid source also fall back cleanly.
    let static_fallback = Sources::new()
        .with("init.js", r#"module.exports = { ok() { return true; } };"#)
        .with_psbc("init.js", GARBAGE);
    let s = Script::new("static_fallback", static_fallback);
    assert!(s.error().is_none(), "static fallback: {:?}", s.error());
    assert_eq!(s.query("ok", []).expect("ok"), Data::from(true));
}

#[test]
#[cfg(all(feature = "runtime", feature = "compiler"))]
fn psbc_only_modules_without_source_text_work_and_report_invalid_bytes() {
    let init_ts = r#"
import { answer } from "./dep.ts";
export function get(): number { return answer(); }
"#;
    let dep_ts = r#"export function answer(): number { return 77; }"#;

    let init_psbc = precompile_module("init.ts", init_ts).expect("precompile init.ts");
    let dep_psbc = precompile_module("dep.ts", dep_ts).expect("precompile dep.ts");

    let sources = Sources::new()
        .with_psbc("init.ts", init_psbc)
        .with_psbc("dep.ts", dep_psbc);

    assert_eq!(sources.entry_path(), "init.ts");
    let paths: Vec<&str> = sources.paths().collect();
    assert_eq!(paths, vec!["dep.ts", "init.ts"]);

    let compiled = sources.compile().expect("compile psbc-only");
    assert!(!compiled.has_source("init.ts"));
    assert_eq!(compiled.source_text("init.ts"), None);

    let script = Script::with_compiled(
        "psbc_only",
        sources,
        compiled,
        ScriptOptions::new().with_ui(false),
    );
    assert!(script.error().is_none(), "psbc-only: {:?}", script.error());
    assert_eq!(script.query("get", []).expect("get"), Data::from(77));

    // Corrupted `.psbc`-only module (no source fallback) returns a clean Syntax error.
    let broken = Sources::new().with_psbc("init.js", b"corrupt".as_slice());
    let err = broken.compile().expect_err("corrupted psbc-only must fail");
    assert_eq!(err.kind, ErrorKind::Syntax);
    assert!(
        err.message.contains("init.js"),
        "expected path in error: {}",
        err.message
    );

    // Mismatched-path `.psbc`-only module (no source fallback) returns a clean Syntax error.
    let wrong = Sources::new().with_psbc(
        "init.js",
        precompile_module("other.js", "module.exports = {};").expect("other"),
    );
    let err = wrong
        .compile()
        .expect_err("mismatched path psbc-only must fail");
    assert_eq!(err.kind, ErrorKind::Syntax);
    assert!(
        err.message.contains("init.js"),
        "expected path in error: {}",
        err.message
    );
}

#[test]
#[cfg(all(feature = "runtime", feature = "compiler"))]
fn compiled_modules_release_after_load_and_redecode_on_demand() {
    let init_js = r#"
const eager = require("./eager");
function boom() {
    throw new Error("boom-from-init");
}
module.exports = {
    value() { return eager.val; },
    loadLazy() { return require("./lazy").tag; },
    fail() { boom(); },
    stack() {
        try { boom(); } catch (e) { return String(e.stack || e.message); }
    },
};
"#;
    let eager_js = r#"module.exports = { val: 19 };"#;
    let lazy_js = r#"module.exports = { tag: "redecoded" };"#;
    let unused_js = r#"module.exports = { neverUsed: true };"#;

    // 1. `.psbc`-only bundle (zero source text retained): eager compile caches all 4 modules;
    //    `Script::with_compiled` (`load_entry`) releases the 2 loaded modules (`init.js`, `eager.js`)
    //    while keeping unloaded slots (`lazy.js`, `unused.js`) warm and preserving `compiled_module_count`.
    let psbc_sources = Sources::new()
        .with_psbc("init.js", precompile_module("init.js", init_js).expect("init psbc"))
        .with_psbc("eager.js", precompile_module("eager.js", eager_js).expect("eager psbc"))
        .with_psbc("lazy.js", precompile_module("lazy.js", lazy_js).expect("lazy psbc"))
        .with_psbc("unused.js", precompile_module("unused.js", unused_js).expect("unused psbc"));

    let psbc_compiled = psbc_sources.compile().expect("compile psbc");
    assert_eq!(psbc_compiled.compiled_module_count(), 4);
    assert_eq!(psbc_compiled.cached_module_count(), 4);

    let script = Script::with_compiled(
        "release_psbc",
        psbc_sources.clone(),
        psbc_compiled.clone(),
        ScriptOptions::new().with_ui(false),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(psbc_compiled.compiled_module_count(), 4);
    assert_eq!(
        psbc_compiled.cached_module_count(),
        2,
        "loaded slots must be released while unloaded sibling slots stay warm"
    );
    assert!(!psbc_compiled.module("init.js").expect("init").has_cached_module());
    assert!(!psbc_compiled.module("eager.js").expect("eager").has_cached_module());
    assert!(psbc_compiled.module("lazy.js").expect("lazy").has_cached_module());
    assert!(psbc_compiled.module("unused.js").expect("unused").has_cached_module());
    assert_eq!(script.query("value", []).expect("value"), Data::from(19));

    // Error messages and `Error.stack` stay intact after `CompiledModule` is released.
    let stack = script.query("stack", []).expect("stack");
    let stack_str = stack.as_str().expect("stack string");
    assert!(
        stack_str.contains("init.js") && stack_str.contains("boom"),
        "expected module path and frame in stack after release, got: {stack_str}"
    );
    let err = script.query("fail", []).expect_err("fail must throw");
    assert!(
        err.message.contains("boom-from-init"),
        "expected error message after release, got: {}",
        err.message
    );

    // Dynamic `require("./lazy")` consumes the warm slot and releases it immediately, leaving `unused.js`.
    assert_eq!(
        script.query("loadLazy", []).expect("loadLazy"),
        Data::from("redecoded")
    );
    assert!(!psbc_compiled.module("lazy.js").expect("lazy").has_cached_module());
    assert_eq!(
        psbc_compiled.cached_module_count(),
        1,
        "dynamically required module must be released right after eval_compiled"
    );

    // Idle GC reclaims remaining never-loaded eagerly precompiled slots.
    script.collect_garbage();
    assert_eq!(psbc_compiled.cached_module_count(), 0);

    // A second VM sharing the same `Compiled` (e.g. second window) re-decodes cleanly and drops again.
    let second_entry = psbc_compiled.with_entry("init.js").expect("with_entry");
    assert_eq!(psbc_compiled.cached_module_count(), 1);
    let second_vm = Script::with_compiled(
        "release_psbc_win2",
        psbc_sources.clone(),
        second_entry,
        ScriptOptions::new().with_ui(false),
    );
    assert_eq!(second_vm.query("value", []).expect("win2 value"), Data::from(19));
    assert_eq!(psbc_compiled.cached_module_count(), 0);
    // Dynamic `require("./lazy")` after release re-decodes from `.psbc` and releases again immediately.
    assert_eq!(
        second_vm.query("loadLazy", []).expect("win2 loadLazy"),
        Data::from("redecoded")
    );
    assert_eq!(psbc_compiled.cached_module_count(), 0);

    // Warming a slot via `with_entry` without loading is also reclaimed by `collect_garbage()`.
    let _warmed = psbc_compiled.with_entry("unused.js").expect("warm unused");
    assert_eq!(psbc_compiled.cached_module_count(), 1);
    script.collect_garbage();
    assert_eq!(psbc_compiled.cached_module_count(), 0);

    // 2. `.psbc` + accompanying source text also releases to 0 (embedded release plugins may carry both).
    let hybrid_sources = Sources::new()
        .with("init.js", init_js)
        .with("eager.js", eager_js)
        .with_psbc("init.js", precompile_module("init.js", init_js).expect("hybrid init"))
        .with_psbc("eager.js", precompile_module("eager.js", eager_js).expect("hybrid eager"));
    let hybrid_compiled = hybrid_sources.compile().expect("compile hybrid");
    assert_eq!(hybrid_compiled.cached_module_count(), 2);
    let hybrid_script = Script::with_compiled(
        "release_hybrid",
        hybrid_sources,
        hybrid_compiled.clone(),
        ScriptOptions::new().with_ui(false),
    );
    assert_eq!(hybrid_script.query("value", []).expect("hybrid value"), Data::from(19));
    assert_eq!(hybrid_compiled.cached_module_count(), 0);

    // 3. Source-only bundle (no `.psbc`) stays cached for incremental `compile_from` reuse.
    let src_sources = Sources::new()
        .with("init.js", init_js)
        .with("eager.js", eager_js)
        .with("lazy.js", lazy_js);
    let src_compiled = src_sources.compile().expect("compile source");
    assert_eq!(src_compiled.cached_module_count(), 3);
    let src_script = Script::with_compiled(
        "keep_src",
        src_sources.clone(),
        src_compiled.clone(),
        ScriptOptions::new().with_ui(false),
    );
    assert_eq!(
        src_compiled.cached_module_count(),
        3,
        "source-only slots without .psbc must stay cached for incremental reuse"
    );
    assert_eq!(
        src_script.query("loadLazy", []).expect("src loadLazy"),
        Data::from("redecoded")
    );
    src_script.collect_garbage();
    assert_eq!(src_compiled.cached_module_count(), 3);

    let updated = src_sources.with("eager.js", "module.exports = { val: 99 };");
    let recompiled = updated.compile_from(&src_compiled).expect("compile_from");
    assert_eq!(recompiled.cached_module_count(), 3);
    src_script.reload(updated).expect("reload");
    assert_eq!(src_script.query("value", []).expect("reloaded value"), Data::from(99));
}

#[test]
#[cfg(feature = "compiler")]
fn non_psbc_and_failed_slots_survive_release_compiled() {
    // Owned-only slot (no `.psbc`, no source).
    let compiled =
        super::compile_one("owned.js", "module.exports = { ok: true };").expect("compile");
    let owned = super::ModuleSlot::precompiled("owned.js".to_owned(), None, None, compiled);
    assert!(owned.has_cached_module());
    assert!(!owned.release_compiled());
    assert!(owned.has_cached_module());
    assert!(owned.get_or_compile().is_ok());

    // Source-only slot (no `.psbc`).
    let src: std::sync::Arc<str> = std::sync::Arc::from("module.exports = { ok: true };");
    let src_compiled = super::compile_one("src.js", &src).expect("compile src");
    let src_slot =
        super::ModuleSlot::precompiled("src.js".to_owned(), Some(src), None, src_compiled);
    assert!(!src_slot.release_compiled());
    assert!(src_slot.has_cached_module());

    // Cached `Err` diagnostic on a `.psbc` slot stays cached across `release_compiled()`.
    let bad_psbc = super::PsbcBytes::from(std::borrow::Cow::Borrowed(b"corrupt".as_slice()));
    let err_slot = super::ModuleSlot::lazy("bad.js".to_owned(), None, Some(bad_psbc));
    let first_err = err_slot.get_or_compile().expect_err("corrupt psbc fails");
    assert!(err_slot.is_cached());
    assert!(!err_slot.has_cached_module());
    assert!(!err_slot.release_compiled());
    assert!(err_slot.is_cached());
    let second_err = err_slot.get_or_compile().expect_err("error stays cached");
    assert_eq!(first_err.message, second_err.message);
}

#[test]
#[cfg(all(feature = "runtime", feature = "compiler"))]
fn dual_entry_psbc_keeps_unloaded_sibling_slot_warm_until_loaded() {
    let shared_js = r#"module.exports = { tag: "shared-ok" };"#;
    let app_js = r#"const s = require("./shared"); module.exports = { role() { return "app:" + s.tag; } };"#;
    let init_js = r#"const s = require("./shared"); module.exports = { role() { return "window:" + s.tag; } };"#;
    let unused_js = r#"module.exports = { idle: true };"#;

    let sources = Sources::new()
        .with_psbc("shared.js", precompile_module("shared.js", shared_js).expect("shared psbc"))
        .with_psbc("app.js", precompile_module("app.js", app_js).expect("app psbc"))
        .with_psbc("init.js", precompile_module("init.js", init_js).expect("init psbc"));

    // 1. Eager bundle: loading `app.js` releases `app.js` and shared helper `shared.js`
    //    immediately while keeping sibling `init.js` warm; `init.js` then consumes its warm
    //    slot and cleanly re-decodes `shared.js`, leaving all slots released.
    let compiled = sources.compile().expect("compile dual-entry bundle");
    assert_eq!(compiled.compiled_module_count(), 3);
    assert_eq!(compiled.cached_module_count(), 3);

    let app_entry = compiled.with_entry("app.js").expect("app entry");
    let app_vm = Script::with_compiled(
        "dual_app",
        sources.clone(),
        app_entry,
        ScriptOptions::new().with_ui(false),
    );
    assert!(app_vm.error().is_none(), "app start: {:?}", app_vm.error());
    assert_eq!(app_vm.query("role", []).expect("app role"), Data::from("app:shared-ok"));
    assert_eq!(compiled.compiled_module_count(), 3);
    assert_eq!(compiled.cached_module_count(), 1);
    assert!(!compiled.module("app.js").expect("app").has_cached_module());
    assert!(!compiled.module("shared.js").expect("shared").has_cached_module());
    assert!(
        compiled.module("init.js").expect("init").has_cached_module(),
        "unloaded sibling init.js slot must stay warm until loaded"
    );

    let init_entry = compiled.with_entry("init.js").expect("init entry");
    let init_vm = Script::with_compiled(
        "dual_init",
        sources.clone(),
        init_entry,
        ScriptOptions::new().with_ui(false),
    );
    assert!(init_vm.error().is_none(), "init start: {:?}", init_vm.error());
    assert_eq!(init_vm.query("role", []).expect("init role"), Data::from("window:shared-ok"));
    assert_eq!(compiled.compiled_module_count(), 3);
    assert_eq!(compiled.cached_module_count(), 0);
    assert!(!compiled.module("app.js").expect("app").has_cached_module());
    assert!(!compiled.module("shared.js").expect("shared").has_cached_module());
    assert!(!compiled.module("init.js").expect("init").has_cached_module());

    // 2. Lazy bundle: pre-warming `with_entry("init.js")` before loading `app.js` keeps
    //    `init.js` warm across `app_vm`'s load, then drops both once `init_vm` loads.
    let lazy = sources.clone().entry("app.js").compile_lazy().expect("compile_lazy");
    assert_eq!(lazy.cached_module_count(), 1);
    let lazy_init_entry = lazy.with_entry("init.js").expect("prewarm init.js");
    assert_eq!(lazy.cached_module_count(), 2);

    let lazy_app = Script::with_compiled(
        "lazy_dual_app",
        sources.clone(),
        lazy.clone(),
        ScriptOptions::new().with_ui(false),
    );
    assert!(lazy_app.error().is_none(), "lazy app: {:?}", lazy_app.error());
    assert_eq!(lazy_app.query("role", []).expect("lazy app role"), Data::from("app:shared-ok"));
    assert!(!lazy.module("app.js").expect("app").has_cached_module());
    assert!(!lazy.module("shared.js").expect("shared").has_cached_module());
    assert!(
        lazy.module("init.js").expect("init").has_cached_module(),
        "pre-warmed lazy init.js slot must stay warm after app.js loads"
    );
    assert_eq!(lazy.cached_module_count(), 1);

    let lazy_init = Script::with_compiled(
        "lazy_dual_init",
        sources.clone(),
        lazy_init_entry,
        ScriptOptions::new().with_ui(false),
    );
    assert!(lazy_init.error().is_none(), "lazy init: {:?}", lazy_init.error());
    assert_eq!(lazy_init.query("role", []).expect("lazy init role"), Data::from("window:shared-ok"));
    assert_eq!(lazy.cached_module_count(), 0);

    // 3. Private single-VM compiles (`with_options` and `reload`) release unused `.psbc`
    //    slots immediately without waiting for `collect_garbage()`.
    let single_sources = sources
        .with_psbc("unused.js", precompile_module("unused.js", unused_js).expect("unused psbc"));
    let private_vm = Script::with_options(
        "private_single",
        single_sources.clone(),
        ScriptOptions::new().with_ui(false),
    );
    assert!(private_vm.error().is_none(), "private start: {:?}", private_vm.error());
    assert_eq!(
        private_vm.inner.compiled.borrow().as_ref().expect("compiled").cached_module_count(),
        0,
        "Script::with_options must release unused .psbc slots immediately"
    );
    private_vm.reload(single_sources).expect("private reload");
    assert_eq!(
        private_vm.inner.compiled.borrow().as_ref().expect("reloaded").cached_module_count(),
        0,
        "Script::reload must release unused .psbc slots immediately"
    );
}

#[test]
#[cfg(all(feature = "runtime", feature = "compiler"))]
fn precompile_module_stripped_omits_source_preserves_stacks_and_executes() {
    let init_ts = r#"export interface Input {
    readonly base: number;
}

function boom(n: number): number {
    if (n > 0) {
        throw new Error("stripped-boom");
    }
    return n;
}

function describe(x: number): string {
    return `value=${x}`;
}

export default {
    compute(input: Input): number {
        return input.base + 23;
    },
    fnSource(): string {
        return describe.toString();
    },
    stack(): string {
        try {
            boom(1);
            return "no-error";
        } catch (e: unknown) {
            return String((e as Error).stack || e);
        }
    },
};
"#;

    let full = precompile_module("init.ts", init_ts).expect("precompile full");
    let stripped = precompile_module_stripped("init.ts", init_ts).expect("precompile stripped");
    assert!(
        stripped.len() < full.len(),
        "stripped .psbc ({}) must be smaller than full .psbc ({})",
        stripped.len(),
        full.len()
    );

    let decoded = psychoscript::CompiledModule::from_bytes(&stripped).expect("decode stripped");
    assert!(decoded.is_source_stripped());
    assert!(decoded.code().is_empty());
    assert_eq!(decoded.name(), "init.ts");

    let sources = Sources::new().with_psbc("init.ts", stripped);
    let script = Script::with_options("stripped_rt", sources, ScriptOptions::new().with_ui(false));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let input = Data::Map(std::collections::BTreeMap::from([(
        "base".to_owned(),
        Data::from(19),
    )]));
    assert_eq!(
        script.query("compute", [input]).expect("compute"),
        Data::from(42)
    );
    let fn_src = script.query("fnSource", []).expect("fnSource");
    assert!(
        fn_src.as_str().is_some_and(|s| s.contains("[native code]")),
        "stripped Function.prototype.toString must return [native code], got: {fn_src:?}"
    );
    let stack = script.query("stack", []).expect("stack");
    let stack_str = stack.as_str().expect("stack string");
    assert!(
        stack_str.contains("boom (init.ts:"),
        "stripped .psbc must preserve function and module name in stack trace, got: {stack_str}"
    );
}

#[test]
#[cfg(not(feature = "compiler"))]
fn no_compiler_decodes_precompiled_psbc_and_rejects_raw_source() {
    let sources = Sources::new().with_psbc("init.js", SMOKE_INIT_PSBC);
    let compiled = sources.compile().expect("decode precompiled psbc");
    assert_eq!(compiled.compiled_module_count(), 1);
    let slot = compiled.slot("init.js").expect("init.js slot");
    assert!(slot.has_cached_module());
    assert!(slot.release_compiled());
    assert!(!slot.has_cached_module());
    assert!(slot.get_or_compile().is_ok());

    let raw = Sources::single("module.exports = { answer: () => 42 };");
    let err = raw
        .compile()
        .expect_err("raw source must fail without compiler");
    assert_eq!(err.kind, ErrorKind::Syntax);
    assert!(
        err.message.contains("compiler"),
        "expected compiler-disabled diagnostic, got: {}",
        err.message
    );

    // Corrupt `.psbc` reports decode error directly rather than falling back to disabled compiler.
    let corrupt_with_src = Sources::new()
        .with("init.js", "module.exports = {};")
        .with_psbc("init.js", b"corrupt".as_slice());
    let err = corrupt_with_src
        .compile()
        .expect_err("corrupt psbc must fail without compiler");
    assert_eq!(err.kind, ErrorKind::Syntax);
    assert!(
        err.message.contains("invalid precompiled module"),
        "expected decode error, got: {}",
        err.message
    );

    let wrong_path = Sources::new()
        .with_psbc("other.js", SMOKE_INIT_PSBC)
        .entry("other.js");
    let err = wrong_path
        .compile()
        .expect_err("mismatched path psbc must fail");
    assert_eq!(err.kind, ErrorKind::Syntax);
    assert!(
        err.message.contains("does not match path"),
        "expected path mismatch error, got: {}",
        err.message
    );
}

#[test]
#[cfg(all(feature = "runtime", not(feature = "compiler")))]
fn no_compiler_boots_prelude_psbc_and_executes_precompiled_module() {
    let sources = Sources::new().with_psbc("init.js", SMOKE_INIT_PSBC);
    let compiled = sources.compile().expect("decode smoke psbc");
    assert_eq!(compiled.cached_module_count(), 1);

    let script = Script::with_compiled(
        "no_compiler_smoke",
        sources,
        compiled.clone(),
        ScriptOptions::new(),
    );
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(
        compiled.cached_module_count(),
        0,
        "loaded .psbc slot must be released after VM boot"
    );

    let res = script.query("check", []).expect("check");
    assert_eq!(res.get("sum").as_i64(), Some(42));
    assert_eq!(res.get("hasTask"), &Data::Bool(true));
    assert_eq!(res.get("hasTimeout"), &Data::Bool(true));
    assert_eq!(res.get("initCleared"), &Data::Bool(true));
    assert_eq!(res.get("abortBefore"), &Data::Bool(false));
    assert_eq!(res.get("abortAfter"), &Data::Bool(true));
    assert_eq!(res.get("abortReason").as_str(), Some("done"));
    assert_eq!(res.get("normalized").as_str(), Some("\u{00e9}"));

    let mut rt = Runtime::new(
        script,
        |s: &Script, cx: &mut Cx<Script>| s.view(cx),
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.state.error().is_none(),
        "render error: {:?}",
        rt.state.error()
    );
    assert!(
        rt.find("no-compiler-row").is_some(),
        "precompiled @rune/ui row must lay out without compiler feature"
    );
}
