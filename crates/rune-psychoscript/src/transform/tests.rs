use std::borrow::Cow;

use rune::{Env, Runtime};

use super::*;
use crate::{Data, ErrorKind, Script, Sources};

#[test]
fn plain_cjs_js_uses_zero_copy_fast_path() {
    let src =
        "const ui = require('@rune/ui');\nmodule.exports = { render() { return ui.text('hi'); } };";
    let out = transform("init.js", src).expect("fast path");
    assert!(matches!(out, Cow::Borrowed(_)));
    assert_eq!(&*out, src);
}

#[test]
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
