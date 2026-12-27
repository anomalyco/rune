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

#[test]
fn arena_handles_three_level_nested_jsx_and_nested_attr_elements() {
    assert_eq!(std::mem::size_of::<text::Edit>(), 24);

    let src = "export const view = <a>{<b>{<c pad={4} />}</b>}</a>;\nconst n: number = 1;\n";
    let out = transform("init.tsx", src).expect("3-level nested jsx");
    assert_eq!(out.lines().count(), src.lines().count(), "{out}");
    assert!(out.contains("__rune_freeze({ pad: 4 })"), "{out}");
    assert!(
        out.contains(
            "__rune_jsx(\"a\", null, __rune_jsx(\"b\", null, __rune_jsx_s(\"c\", __rune_t0, null)))"
        ),
        "{out}"
    );
    assert!(out.contains("exports.view = view;"), "{out}");

    let nested_attr = "const el = <box pad={8} icon={<box w={4} a={y} />} tail={z} />;";
    let nested_out = transform("attr.tsx", nested_attr).expect("nested attr jsx");
    assert!(
        nested_out.contains(
            "const __rune_t0 = __rune_freeze({ pad: 8 }); const __rune_t1 = __rune_freeze({ w: 4 });"
        ),
        "{nested_out}"
    );
    assert!(
        nested_out.contains(
            "__rune_jsx_s(\"box\", __rune_t0, { icon: __rune_jsx_s(\"box\", __rune_t1, { a: y }), tail: z })"
        ),
        "{nested_out}"
    );

    let multi = "const x = <box>{f(<a>{1 as number}</a>, <b/>)}</box>;";
    let multi_out = transform("multi.tsx", multi).expect("multi jsx in expr");
    assert!(
        multi_out.contains(
            "__rune_jsx(\"box\", null, f(__rune_jsx(\"a\", null, 1          ), __rune_jsx(\"b\", null)))"
        ),
        "{multi_out}"
    );
}

#[test]
fn interns_duplicate_hoisted_templates_with_deterministic_ids() {
    let plain = "const els = [<box w={1} />, <box w={1} />];";
    let plain_out = transform("plain.tsx", plain).expect("plain dup");
    assert!(
        plain_out.starts_with("const __rune_t0 = __rune_freeze({ w: 1 }); "),
        "{plain_out}"
    );
    assert_eq!(
        plain_out
            .matches("__rune_jsx_s(\"box\", __rune_t0, null)")
            .count(),
        2,
        "{plain_out}"
    );

    let src = "const __rune_t = 0;\nconst els = [<box w={4} h={8} />, <box pad={2} />, <box h={8} w={4} />];\n";
    let (out, freeze) = transform_module("dup.tsx", src).expect("dup templates");
    assert_eq!(freeze.as_deref(), Some("__rune_freeze"));
    assert!(
        out.starts_with(
            "const __rune_t0_0 = __rune_freeze({ h: 8, w: 4 }); const __rune_t0_1 = __rune_freeze({ pad: 2 }); "
        ),
        "{out}"
    );
    assert_eq!(out.matches("__rune_freeze(").count(), 2, "{out}");
    assert!(
        out.contains(
            "[__rune_jsx_s(\"box\", __rune_t0_0, null), __rune_jsx_s(\"box\", __rune_t0_1, null), __rune_jsx_s(\"box\", __rune_t0_0, null)]"
        ),
        "{out}"
    );
}

#[test]
fn write_js_string_literal_matches_char_by_char_escaping() {
    let cases = [
        "",
        "plain ascii 123",
        "quote\"and'apostrophe",
        "back\\slash",
        "lines\n\r\ttabs",
        "\u{2028}\u{2029}",
        "a\"b\\c\nd\re\tf\u{2028}g\u{2029}h",
        "café — €100 🚀",
        "\\\"\\\n\r\t\u{2028}\u{2029}\"",
    ];
    let mut buf = String::from("prefix:");
    for s in cases {
        let mut expected = String::from("\"");
        for ch in s.chars() {
            match ch {
                '\\' => expected.push_str("\\\\"),
                '"' => expected.push_str("\\\""),
                '\n' => expected.push_str("\\n"),
                '\r' => expected.push_str("\\r"),
                '\t' => expected.push_str("\\t"),
                '\u{2028}' => expected.push_str("\\u2028"),
                '\u{2029}' => expected.push_str("\\u2029"),
                c => expected.push(c),
            }
        }
        expected.push('"');
        let start = buf.len();
        text::write_js_string_literal(s, &mut buf);
        assert_eq!(&buf[start..], expected, "input: {s:?}");
    }
    assert!(buf.starts_with("prefix:"));
}

#[test]
fn arena_ts_erasure_asi_semicolons_and_duplicate_static_attrs() {
    let ts = "const a: number = 1 as number\n(foo)()\ntype T = string\n(bar)()\nexport default 42\n";
    let js = transform("asi.ts", ts).expect("asi ts");
    assert_eq!(js.lines().count(), ts.lines().count(), "{js}");
    assert!(
        js.contains("const a         = 1          ;\n(foo)()\n;\n(bar)()\nexports.__esModule = true; exports.default = 42;\n"),
        "{js}"
    );

    let dup = "const el = [<box w={10} w={20} />, <box w={10} pad={4} w={20} />];";
    let dup_js = transform("dup_attr.tsx", dup).expect("dup static attrs");
    assert!(
        dup_js.contains("__rune_jsx(\"box\", { w: 10, w: 20 })"),
        "{dup_js}"
    );
    assert!(
        dup_js.contains("__rune_jsx_s(\"box\", __rune_t0, { w: 10, w: 20 })"),
        "{dup_js}"
    );
    assert_eq!(
        dup_js.matches("__rune_freeze({ pad: 4 })").count(),
        1,
        "{dup_js}"
    );
}

#[test]
fn deep_jsx_member_chains_and_sibling_nesting_return_syntax_error_without_overflow() {
    // Normal and moderately deep JSX member chains (both identifier and `this` roots) lower cleanly.
    assert_eq!(
        transform("ok.jsx", "<A.B.C />;").expect("A.B.C"),
        "__rune_jsx(A.B.C, null);"
    );
    assert_eq!(
        transform("this.jsx", "<this.Ui.Card.Header />;").expect("this.Ui.Card.Header"),
        "__rune_jsx(this.Ui.Card.Header, null);"
    );
    let mid_chain = format!("<a{}/>;", ".b".repeat(200));
    let mid_out = transform("mid.jsx", &mid_chain).expect("200-segment JSX member chain");
    assert_eq!(
        mid_out,
        format!("__rune_jsx(a{}, null);", ".b".repeat(200))
    );
    assert!(
        crate::precompile_module("mid.jsx", &mid_chain).is_ok(),
        "200-segment JSX member chain must precompile"
    );

    // Iterative `collect_binding_names` keeps left-to-right declaration order across nested patterns.
    let destr_out = transform(
        "destr.ts",
        "export const { a, b: [c, d = 1, ...e], ...f } = src;",
    )
    .expect("nested destructuring export");
    assert!(
        destr_out.contains(
            "exports.a = a; exports.c = c; exports.d = d; exports.e = e; exports.f = f;"
        ),
        "{destr_out}"
    );

    // Exact issue #12059 repro (`<a.b.b...b/>` x 200_000) and `this`-rooted sibling.
    for (path, src) in [
        ("init.jsx", format!("<a{}/>;", ".b".repeat(200_000))),
        ("this_deep.jsx", format!("<this{}/>;", ".b".repeat(200_000))),
        ("member.tsx", format!("a{};", ".b".repeat(200_000))),
        ("nonnull.ts", format!("a{};", "!".repeat(200_000))),
        (
            "esm_member.js",
            format!("export const x = a{};", ".b".repeat(200_000)),
        ),
        ("sum.tsx", format!("1{};", "+1".repeat(10_000))),
        ("calls.tsx", format!("f{};", "()".repeat(10_000))),
        (
            "multiline_jsx_expr.tsx",
            format!("<box>{{\n  a{}\n}}</box>;", ".b".repeat(10_000)),
        ),
        (
            "nested_jsx.jsx",
            format!("{}x{};", "<a>".repeat(2_500), "</a>".repeat(2_500)),
        ),
        (
            "nested_frag.jsx",
            format!("{}x{};", "<>".repeat(2_500), "</>".repeat(2_500)),
        ),
    ] {
        let err = transform(path, &src)
            .expect_err(&format!("{path}: expected nesting Syntax error"));
        assert_eq!(err.kind, ErrorKind::Syntax, "{path}: {err:?}");
        assert!(
            err.message.contains("nested more than 2000 levels deep"),
            "{path}: unexpected message: {}",
            err.message
        );

        let pre_err = crate::precompile_module(path, &src)
            .expect_err(&format!("{path}: precompile_module must return Syntax error"));
        assert_eq!(pre_err.kind, ErrorKind::Syntax, "{path}: {pre_err:?}");
        assert!(
            pre_err.message.contains("nested more than 2000 levels deep"),
            "{path}: unexpected precompile message: {}",
            pre_err.message
        );
    }

    // `Sources::compile` path on the exact repro.
    let deep_jsx = format!("<a{}/>;", ".b".repeat(200_000));
    let src_err = crate::Sources::new()
        .with("init.jsx", deep_jsx)
        .compile()
        .expect_err("Sources::compile must reject 200k JSX member chain");
    assert_eq!(src_err.kind, ErrorKind::Syntax);
    assert!(
        src_err.message.contains("nested more than 2000 levels deep"),
        "unexpected Sources::compile message: {}",
        src_err.message
    );
}

#[test]
fn pick_fresh_ident_handles_gaps_overflows_overlaps_and_large_collision_runs() {
    assert_eq!(
        pick_fresh_ident("const x = 1;", "__rune_freeze"),
        "__rune_freeze"
    );
    assert_eq!(
        pick_fresh_ident("const __rune_freeze = 1;", "__rune_freeze"),
        "__rune_freeze0_"
    );
    assert_eq!(
        pick_fresh_ident(
            "// __rune_freeze __rune_freeze0_ __rune_freeze2_",
            "__rune_freeze"
        ),
        "__rune_freeze1_"
    );
    assert_eq!(
        pick_fresh_ident(
            "// __rune_freeze __rune_freeze00_ __rune_freeze0x __rune_freeze0",
            "__rune_freeze"
        ),
        "__rune_freeze0_"
    );
    assert_eq!(
        pick_fresh_ident(
            "// __rune_freeze __rune_freeze99999999999999999999999999999_ __rune_freeze18446744073709551615_",
            "__rune_freeze"
        ),
        "__rune_freeze0_"
    );
    assert_eq!(
        pick_fresh_ident("// __rune_t __rune_t0_0", "__rune_t"),
        "__rune_t1_"
    );
    assert_eq!(pick_fresh_ident("aaa0_", "aa"), "aa1_");
    assert_eq!(
        pick_fresh_ident(
            "const __rune_\\u0066reeze0_ = 1; const __rune_\\u{66}reeze1_ = 2;",
            "__rune_freeze"
        ),
        "__rune_freeze2_"
    );

    const N: usize = 20_000;
    let mut src = String::with_capacity(N * 38 + 64);
    src.push_str("// __rune_freeze __rune_t");
    for i in 0..N {
        write!(src, " __rune_freeze{i}_ __rune_t{i}_").ok();
    }
    src.push_str("\nconst el = <box a=\"1\" />;\n");

    let start = rune::time::now();
    let (out, freeze) = transform_module("fresh_large.jsx", &src).expect("transform_module");
    let elapsed = start.elapsed();

    assert_eq!(freeze.as_deref(), Some("__rune_freeze20000_"));
    assert!(
        out.contains("const __rune_t20000_0 = __rune_freeze20000_({ a: \"1\" });"),
        "unexpected hoisted preamble"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "pick_fresh_ident took {elapsed:?} for {N} collision tokens (expected linear time)"
    );
}

#[test]
fn split_static_attrs_deduplicates_multi_duplicates_and_scales_to_large_attr_lists() {
    let multi = "const el = [<box z={1} dup={10} a={2} dup={20} m={3} dup={30} />, <box px={1} w={2} px={3} pl={4} />];";
    let multi_js = transform("multi_dup.tsx", multi).expect("multi dup attrs");
    assert!(
        multi_js.contains("__rune_freeze({ a: 2, m: 3, z: 1 })"),
        "{multi_js}"
    );
    assert!(
        multi_js.contains("__rune_jsx_s(\"box\", __rune_t0, { dup: 10, dup: 20, dup: 30 })"),
        "{multi_js}"
    );
    assert!(multi_js.contains("__rune_freeze({ w: 2 })"), "{multi_js}");
    assert!(
        multi_js.contains("__rune_jsx_s(\"box\", __rune_t1, { px: 1, px: 3, pl: 4 })"),
        "{multi_js}"
    );

    const N: usize = 20_000;
    let mut src = String::with_capacity(N * 8 + 64);
    src.push_str("const el = <box dup={1}");
    for i in 0..N {
        write!(src, " a{i}").ok();
    }
    src.push_str(" dup={2} />;\n");

    let start = rune::time::now();
    let out = transform("many_attrs.jsx", &src).expect("transform many attrs");
    let elapsed = start.elapsed();

    assert!(
        out.contains("__rune_jsx_s(\"box\", __rune_t0, { dup: 1, dup: 2 })"),
        "duplicate attrs at opposite ends must stay dynamic"
    );
    assert!(
        out.contains("a0: true, a1: true, a10: true") && out.contains("a19999: true"),
        "unique static attrs must hoist in deterministic sorted order"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "split_static_attrs took {elapsed:?} for {N} attrs (expected O(A log A))"
    );
}
