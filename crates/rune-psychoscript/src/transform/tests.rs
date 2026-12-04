use std::borrow::Cow;

#[cfg(feature = "runtime")]
use rune::{Env, Runtime};

use super::*;
use crate::ErrorKind;
#[cfg(feature = "runtime")]
use crate::{Data, Script, Sources};

#[test]
fn plain_cjs_js_uses_zero_copy_fast_path() {
    let src =
        "const ui = require('@rune/ui');\nmodule.exports = { render() { return ui.text('hi'); } };";
    let out = transform("init.js", src).expect("fast path");
    assert!(matches!(out, Cow::Borrowed(_)));
    assert_eq!(&*out, src);
}

#[test]
#[cfg(feature = "runtime")]
fn strips_erasable_typescript_and_preserves_line_numbers() {
    let ts = r#"import type { Unused } from "./types";
interface User {
  id: number;
  name: string;
}
type Role = "admin" | "guest";
declare const ambientValue: number;

abstract class Base<T> {
  abstract tag(): string;
  public readonly prefix: string = "u:";
  protected wrap<U>(v: U): U { return v; }
}

class Account extends Base<User> implements User {
  public id: number;
  public name!: string;
  override tag(): string { return this.prefix + this.name; }
  constructor(id: number, name?: string) {
    super();
    this.id = id;
    this.name = (name ?? "anon") as string;
  }
}

const config = { role: "admin" } satisfies { role: Role };
const acc = new Account(7, "Ada");
const forced = acc.name!;
const identity = <T,>(x: T): T => x;
const result = identity<string>(acc.tag()) + ":" + config.role + ":" + forced;
module.exports = { result() { return result; } };
"#;
    let js = transform("init.ts", ts).expect("transform ts");
    assert_eq!(
        ts.lines().count(),
        js.lines().count(),
        "transformed JS must keep identical line count"
    );

    let script = Script::new("ts-strip", Sources::new().with("init.ts", ts));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(
        script.query("result", []).expect("result"),
        Data::from("u:Ada:admin:Ada")
    );
}

#[test]
fn rejects_non_erasable_typescript_syntax() {
    let cases = [
        ("enum Color { Red, Blue }", "enum"),
        ("namespace Foo { export const x = 1; }", "namespace"),
        ("module Bar { export const y = 2; }", "namespace"),
        (
            "class Box { constructor(public x: number) {} }",
            "parameter properties",
        ),
        (
            "class Box { constructor(readonly x: number) {} }",
            "parameter properties",
        ),
    ];
    for (src, needle) in cases {
        let err = transform("bad.ts", src).expect_err(&format!("expected error for: {src}"));
        assert_eq!(err.kind, ErrorKind::Syntax);
        assert!(
            err.message.contains("erasable TypeScript"),
            "missing erasable guidance in: {}",
            err.message
        );
        assert!(
            err.message.contains(needle),
            "expected `{needle}` in: {}",
            err.message
        );
    }
}

#[test]
#[cfg(feature = "runtime")]
fn lowers_esm_imports_exports_and_reexports() {
    let sources = Sources::new()
        .with(
            "math.ts",
            r#"
export const factor: number = 10;
export function add(a: number, b: number): number { return a + b; }
export class Counter {
  public n: number = 0;
  inc(by: number): number { this.n += by; return this.n; }
}
const secret: number = 42;
export { secret as answer };
export default function multiply(a: number, b: number): number {
  return a * b;
}
"#,
        )
        .with(
            "barrel.ts",
            r#"
export { add, answer as theAnswer } from "./math";
export * from "./math";
export * as mathNs from "./math";
"#,
        )
        .with(
            "destr.ts",
            r#"
const src = { alpha: 3, beta: 4 };
export const { alpha, beta: renamed } = src;
export const [first, second] = [5, 6];
"#,
        )
        .with(
            "flag.ts",
            r#"
export const state: { ran: boolean } = { ran: false };
"#,
        )
        .with(
            "side.ts",
            r#"
import { state } from "./flag";
state.ran = true;
"#,
        )
        .with(
            "init.ts",
            r#"
import "./side";
import { state } from "./flag";
import mul, { factor, Counter } from "./math";
import { add, theAnswer, mathNs } from "./barrel";
import * as destr from "./destr";

export default {
  probe(): string {
    const c = new Counter();
    c.inc(2);
    return [
      mul(3, factor),
      add(1, 2),
      theAnswer,
      mathNs.factor,
      c.n,
      destr.alpha,
      destr.renamed,
      destr.first,
      destr.second,
      state.ran === true,
    ].join("|");
  },
};
"#,
        );

    let script = Script::new("esm", sources);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(
        script.query("probe", []).expect("probe"),
        Data::from("30|3|42|10|2|3|4|5|6|true")
    );
}

#[test]
#[cfg(feature = "runtime")]
fn entry_export_default_arrow_function_renders_directly() {
    let sources = Sources::new().with(
        "init.ts",
        r#"
import ui from "@rune/ui";
interface ViewCtx { dark: boolean; }
export default (view: ViewCtx) => ui.col([ui.text(view.dark ? "dark-ts" : "light-ts", { key: "hello" })]);
"#,
    );
    let script = Script::new("arrow-entry", sources);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |s, cx| s.view(cx),
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.presented("hello").is_some(), "expected hello node");
    assert!(rt.state.log().is_empty(), "logs: {:?}", rt.state.log());
}

#[test]
#[cfg(feature = "runtime")]
fn runtime_stack_trace_preserves_exact_ts_line_number() {
    // Line 12 is the deliberate throw inside `boom`.
    let ts = "\
import type { X } from './unused';
interface Props {
  label: string;
  count: number;
}
type Mode = 'a' | 'b';

function helper(p: Props, m: Mode): string {
  const tag = (p.label as string) + ':' + m;
  return tag;
}
function boom(p: Props): never {
  throw new Error('boom-on-line-13:' + helper(p, 'a'));
}
export default {
  run(): string { return boom({ label: 'ok', count: 1 }); },
};
";
    let script = Script::new("line-map", Sources::new().with("init.ts", ts));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let err = script.query("run", []).expect_err("expected throw");
    assert!(
        err.message.contains("init.ts:13:"),
        "expected exact line 13 in stack trace, got:\n{}",
        err.message
    );
}

#[test]
#[cfg(feature = "runtime")]
fn from_dir_loads_ts_and_skips_d_ts_files() {
    let dir = std::env::temp_dir().join(format!("rune-psychoscript-ts-dir-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(dir.join("sub")).expect("mkdir");
    std::fs::write(
        dir.join("types.d.ts"),
        "export interface GlobalOnly { value: number; }\n",
    )
    .expect("write d.ts");
    std::fs::write(
        dir.join("sub/index.ts"),
        "export const greeting: string = 'hello-from-index-ts';\n",
    )
    .expect("write index.ts");
    std::fs::write(
        dir.join("init.ts"),
        "import { greeting } from './sub';\nexport default { ping(): string { return greeting; } };\n",
    )
    .expect("write init.ts");

    let sources = Sources::from_dir(&dir).expect("from_dir");
    std::fs::remove_dir_all(&dir).ok();

    assert_eq!(sources.entry_path(), "init.ts");
    assert!(sources.get("types.d.ts").is_none(), ".d.ts must be skipped");
    let script = Script::new("dir-ts", sources);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(
        script.query("ping", []).expect("ping"),
        Data::from("hello-from-index-ts")
    );
}

#[test]
#[cfg(feature = "runtime")]
fn erases_catch_chain_assignment_targets_and_accessor_definite() {
    let acc_src = "class Box { public accessor x!: number; }";
    let acc_js = transform("acc.ts", acc_src).expect("transform accessor");
    assert!(
        !acc_js.contains("public") && !acc_js.contains('!') && !acc_js.contains(": number"),
        "accessor TS syntax must be erased, got: {acc_js}"
    );

    let err = transform("angle.ts", "const x = <number>1;").expect_err("reject angle assertion");
    assert_eq!(err.kind, ErrorKind::Syntax);
    assert!(err.message.contains("as T"), "msg: {}", err.message);

    let ts = r#"
class Counter {
  n?: number;
  constructor() { this.n = 1; }
  bump(): number {
    this.n! += 2;
    return this.n!;
  }
}

export default {
  probe(): string {
    let caught = "";
    try {
      throw new Error("boom");
    } catch (e: unknown) {
      caught = (e as Error).message;
    }

    const obj: { fn?: <T>(x: T) => T } = { fn: <T,>(x: T): T => x };
    const chained = obj?.fn<string>("ok");
    const map = new Map<string, { v?: number }>([["k", { v: 9 }]]);
    const fromMap = map.get("k")?.v!;

    let a: number | undefined = 0;
    a! = 1;
    (a as any) = 2;
    a!++;
    const counter = new Counter();
    const bumped = counter.bump();
    [a!] = [10];
    const o = { x: 20 };
    ({ x: a! } = o);

    return [caught, chained, fromMap, bumped, a].join("|");
  },
};
"#;
    let script = Script::new("node-level", Sources::new().with("init.ts", ts));
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(
        script.query("probe", []).expect("probe"),
        Data::from("boom|ok|9|3|20")
    );
}

#[test]
#[cfg(feature = "runtime")]
fn handles_adjacent_exports_asi_strict_mode_and_callable_reexports() {
    let sources = Sources::new()
        .with(
            "adj.ts",
            "export function f(): number { return 1; }export function g(): number { return 2; }export const h: number = 3;",
        )
        .with("side_flag.ts", "export const flag = { ran: false };")
        .with("side.ts", "import { flag } from './side_flag'; flag.ran = true;")
        .with("re_side.ts", "export {} from './side';")
        .with(
            "callable.js",
            "function fn() { return 5; } fn.extra = 99; module.exports = fn;",
        )
        .with("re_call.ts", "export * from './callable';")
        .with(
            "asi_default.ts",
            "let calls = 0;
function bump() { calls += 1; }
export default function() { return 7; }
(bump)()
export function getCalls() { return calls; }
",
        )
        .with(
            "asi_types.ts",
            "let log = '';
function hit(s: string) { log += s; }
let a = 1
type X = string
(hit)('A')
const b: unknown = 2
const c = b as number
(hit)('B')
export const out = log + a + c;
",
        )
        .with(
            "init.ts",
            r#"
import "./re_side";
import { flag } from "./side_flag";
import { f, g, h } from "./adj";
import { extra } from "./re_call";
import defFn, { getCalls } from "./asi_default";
import { out } from "./asi_types";

export default {
  probe(): string {
    return [f(), g(), h, flag.ran, extra, defFn(), getCalls(), out].join("|");
  },
};
"#,
        );
    let script = Script::new("asi-esm", sources);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(
        script.query("probe", []).expect("probe"),
        Data::from("1|2|3|true|99|7|1|AB12")
    );

    // ESM modules run in strict mode (undeclared global assignment throws ReferenceError).
    let strict_src = Sources::new().with(
        "init.ts",
        "export const x = 1;
export default { bad() { undeclaredGlobal = 1; } };",
    );
    let strict_script = Script::new("esm-strict", strict_src);
    assert!(strict_script.error().is_none());
    let err = strict_script
        .query("bad", [])
        .expect_err("strict mode must reject undeclared assignment");
    assert!(
        err.message.contains("ReferenceError") || err.message.contains("undeclaredGlobal"),
        "got: {}",
        err.message
    );
}

#[test]
#[cfg(feature = "runtime")]
fn mixed_default_and_named_entry_preserves_hot_state_exports() {
    let v1 = Sources::new().with(
        "init.ts",
        r#"
import ui from "@rune/ui";
let count: number = 41;
export function saveHotState() { return { count }; }
export function loadHotState(s: { count: number }) { count = s.count + 1; }
export function current(): number { return count; }
export default function render() {
  return ui.col([ui.text(String(count), { key: "cnt" })]);
}
"#,
    );
    let script = Script::new("mixed-entry", v1.clone());
    assert!(script.error().is_none(), "start: {:?}", script.error());
    assert_eq!(script.query("current", []).expect("v1"), Data::from(41));

    script.reload(v1).expect("reload");
    assert_eq!(
        script.query("current", []).expect("v2"),
        Data::from(42),
        "saveHotState/loadHotState named exports must survive export default function render"
    );
}

#[test]
fn contains_esm_keyword_skips_comments_strings_keys_and_member_accesses() {
    let non_esm_cases = [
        "const o = { import: avail };",
        "const o = { export: { kind: \"idle\" } };",
        "const o = { import /* comment */ : avail, export /* c */ : {} };",
        "// import x from \"y\"\nconst a = 1;",
        "/* export default function f() {} */\nconst a = 1;",
        "const cmd = \"export PATH=/usr/bin\";",
        "const cmd = 'import x from \"y\"';",
        "const escaped = \"hello \\\" export default 1\";",
        "const tpl = `export FOO=${bar(\"export\")}`;",
        "const nested = `prefix ${`inner export ${1}`} import suffix`;",
        "obj.export = 1; obj.import = 2;",
        "if (caps.import && obj?.export) {}",
        "obj.\n  export = 1;",
        "const re = /export default 1/g;",
        "let imported = 1; let exported = 2;",
    ];
    for src in non_esm_cases {
        assert!(
            !contains_esm_keyword(src),
            "expected false for non-ESM source: {src}"
        );
        let out = transform("init.js", src).expect("zero-copy CJS fast path");
        assert!(
            matches!(out, Cow::Borrowed(_)),
            "expected zero-copy Cow::Borrowed for: {src}"
        );
    }

    let esm_cases = [
        "import x from \"y\";",
        "import \"y\";",
        "import { a, b } from \"y\";",
        "import * as ns from \"y\";",
        "export default 1;",
        "export const a = 1;",
        "export { a };",
        "export function f() {}",
        "export * from \"y\";",
        "const re = /'/;\nexport default 1;",
        "const re = /`/;\nexport default 1;",
        "return /`/;\nexport const x = 1;",
        "const s = `a ${`b`} c`;\nexport const x = 1;",
        "/* leading comment */ export default function render() {}",
        // Opus + Gemini adversarial false-negative regression cases:
        "const esc = s => `<a title=\"${s.replace(/\"/g, \"&quot;\")}\">`; export default esc;",
        "const s = `${x.replace(/`/g, \"\")}`;\nexport default s;",
        "const s = `${x.replace(/{/g, \"\")}`;\nexport default s;",
        "\u{FEFF}export default function render() {}",
        "\u{00A0}export const x = 1;",
        "if (c) /`/.test(s);\nexport default 1;",
        "const x = a / /`/.source.length;\nexport default x;",
        "let x = a++ / 2; export const y = b / 2;",
        "let x = obj.return / 2; export const y = b / 2;",
        "const x = 1.\nexport default x;",
        "\"a \\\r\n`b\";\nexport default 1;",
        "// comment\u{2028}export default 1;",
        "// comment\rexport default 1;",
        "function f() {} /`/.test(s);\nexport default 1;",
    ];
    for src in esm_cases {
        assert!(
            contains_esm_keyword(src),
            "expected true for ESM source: {src}"
        );
    }
}
