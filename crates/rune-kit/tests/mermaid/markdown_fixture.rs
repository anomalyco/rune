//! Golden element trees for a broad Markdown document: headings, wrapped paragraphs, lists,
//! task items, quotes, highlighted and plain code, a table, links, mermaid diagrams, and one
//! document still streaming in. Rendered headless with the OpenCode theme's fonts and tokens
//! in both appearances, then compared with `tests/golden/*.json`.
//!
//! Run: `cargo test -p rune-kit --features mermaid --test mermaid markdown_fixture::`.
//! Accept an intended change by re-running with `RUNE_BLESS=1`, then review the golden diff.
//! On a mismatch the fresh tree is written next to the build output (path in the failure).

use std::fmt::Write as _;
use std::path::PathBuf;

use rune::text::TextSystem;
use rune::{Cx, El, Env, Runtime, col};
#[cfg(feature = "syntax")]
use rune_kit::markdown::{Block, parse};
#[cfg(feature = "syntax")]
use rune_kit::syntax;
use rune_kit::{Markdown, MarkdownStyle};

const DOC: &str = r#"## What's happening

The server sends a heartbeat every **10 seconds**, but `stream.ts` only reconnects on an `error` event. When the machine sleeps, the TCP connection goes half-open: the *client* never sees an error, so it waits forever. See [the retry notes](https://example.com/retry) for the long version, which is deliberately wordy so that this paragraph has to wrap onto several lines at every width.

Two smaller issues make it worse:

- `backoff.ts` resets its delay on *every* message, so a flapping server is retried at full speed.
- The sidebar store ignores `session.updated` events that arrive before the first list fetch.
  - A nested point with `code` in it.

### The fix

Treat silence as failure. If no event or heartbeat arrives for 25 seconds, close the stream and reconnect with backoff:

```ts
const QUIET_MS = 25_000

function watchdog(stream: EventStream, reconnect: () => void) {
  let timer = setTimeout(fire, QUIET_MS) // restarted on every message
  function fire() {
    stream.close()
    reconnect()
  }
  stream.on("message", () => {
    clearTimeout(timer)
    timer = setTimeout(fire, QUIET_MS)
  })
}
```

```
plain text fence, no language
  keeps its   spacing
```

> Quoted advice: the reset must wait for a healthy minute.
> It spans two lines.

1. **Watchdog**: closes and reopens the stream after 25 s of silence.
2. **Backoff**: the delay only resets after a minute of healthy traffic.
3. **Sidebar**: early events are queued until the list loads.

- [x] watchdog added
- [ ] reconnect test
- [ ] docs

| Case | Delay | Resets |
| :--- | ---: | :---: |
| flapping | 1s, 2s, 4s | no |
| healthy minute | 1s | yes |
| capped | 30s | no |

---

```mermaid
graph TD
  A[Event arrives] --> B{Quiet for 25 s?}
  B -- yes --> C[Close stream]
  C --> D[Reconnect with backoff]
  B -- no --> A
```

```mermaid
sequenceDiagram
  participant C as Client
  participant S as Server
  C->>S: open stream
  S-->>C: heartbeat
  Note over C: 25 s of silence
  C->>S: reconnect
```

```mermaid
graph LR
  this is not valid
```

Done. All 14 tests in `src/net` pass.
"#;

const STREAMING: &str = "I'll add a test that drives the backoff with a fake clock.\n\n- a flapping server that fails right after each message;\n- a stream that stays healthy for a minute\n\n| Case | Delay |\n| --- | --- |\n| flapping | 1s |\n| healthy | 1";

const STREAMING_FENCE: &str = "Here is the test:\n\n```ts\nimport { expect, test } from \"bun:test\"\n\ntest(\"flapping keeps backing off\", () => {\n  const clock = fakeClock()\n  const delays = [1, 2, 3].map(() => b.fail())";

struct S {
    src: &'static str,
    dark: bool,
    streaming: bool,
}

fn view(s: &S, _: &mut Cx<S>) -> El {
    let kit = rune_theme_opencode::kit(s.dark);
    col().w_full().padding(16.0).child(
        Markdown::new(s.src).style(MarkdownStyle::from_kit(kit)).streaming(s.streaming).build(kit),
    )
}

fn render(src: &'static str, dark: bool, streaming: bool, width: f32) -> String {
    let text = TextSystem::new(rune_theme_opencode::FONTS, rune_theme_opencode::FAMILIES);
    let mut rt = Runtime::with_text(S { src, dark, streaming }, view, (width, 900.0), Env::new(dark, 2.0), text);
    // Keep stored golden JSONs bit-identical to linear-light token resolution.
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    rt.frame(1.0);
    let mut out = String::from("[\n");
    let els = rt.elements();
    for (i, e) in els.iter().enumerate() {
        let r = e.rect;
        write!(
            out,
            "{{\"path\":{},\"role\":{},\"rect\":[{:.2},{:.2},{:.2},{:.2}],\"fill\":{}",
            json_str(&e.path),
            json_str(e.role),
            r[0],
            r[1],
            r[2],
            r[3],
            json_str(&e.fill.hex()),
        ).ok();
        if let Some(k) = &e.key { write!(out, ",\"key\":{}", json_str(k)).ok(); }
        if let Some(t) = &e.text { write!(out, ",\"text\":{}", json_str(t)).ok(); }
        if let Some(c) = e.text_color { write!(out, ",\"color\":{}", json_str(&c.hex())).ok(); }
        if e.opacity != 1.0 { write!(out, ",\"opacity\":{:.3}", e.opacity).ok(); }
        out.push('}');
        out.push_str(if i + 1 < els.len() { ",\n" } else { "\n" });
    }
    out.push_str("]\n");
    out
}

/// Encodes `s` as a JSON string (RFC 8259), escaping non-printable Unicode (such as bidi
/// isolates and narrow no-break spaces) with `\uXXXX` so goldens stay valid JSON and readable in
/// diffs.
fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() || (!c.is_ascii() && c.escape_debug().next() == Some('\\')) => {
                let mut buf = [0u16; 2];
                for u in c.encode_utf16(&mut buf) {
                    write!(out, "\\u{u:04x}").ok();
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn check(name: &str, actual: String) {
    rune::rune_json::parse(&actual)
        .unwrap_or_else(|e| panic!("golden {name} is not valid JSON: {e}"));
    check_ext(name, "json", actual);
}

fn check_ext(name: &str, ext: &str, actual: String) {
    let golden = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(format!("{name}.{ext}"));
    if std::env::var_os("RUNE_BLESS").is_some_and(|v| v != "0") {
        std::fs::create_dir_all(golden.parent().unwrap()).unwrap();
        std::fs::write(&golden, &actual).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&golden).unwrap_or_else(|_| panic!("missing golden {name}; run with RUNE_BLESS=1"));
    let want = want.replace("\r\n", "\n");
    if want != actual {
        let fresh = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.{ext}"));
        std::fs::write(&fresh, &actual).unwrap();
        let line = want.lines().zip(actual.lines()).position(|(a, b)| a != b).unwrap_or(want.lines().count().min(actual.lines().count()));
        panic!(
            "golden differs: {name} (first difference at line {})\n  golden: {}\n  fresh:  {}\n  accept with RUNE_BLESS=1 after review",
            line + 1,
            golden.display(),
            fresh.display(),
        );
    }
}

#[test]
fn json_str_escapes_valid_json() {
    let sample = "a\"b\\c'd\0\x08\x0c\n\r\t\x1f\x7f•\u{202f}\u{2066}hi\u{2069}\u{e0001}";
    let encoded = json_str(sample);
    assert_eq!(
        encoded,
        r#""a\"b\\c'd\u0000\b\f\n\r\t\u001f\u007f•\u202f\u2066hi\u2069\udb40\udc01""#,
    );
    let decoded = rune::rune_json::parse(&encoded)
        .expect("valid JSON string")
        .root()
        .as_str()
        .expect("string")
        .to_owned();
    assert_eq!(decoded, sample);
}

#[test]
fn session_dark() { check("session-dark", render(DOC, true, false, 720.0)); }

#[test]
fn session_light() { check("session-light", render(DOC, false, false, 720.0)); }

#[test]
fn narrow_dark() { check("narrow-dark", render(DOC, true, false, 340.0)); }

#[test]
fn narrow_light() { check("narrow-light", render(DOC, false, false, 340.0)); }

#[test]
fn streaming_table_dark() { check("streaming-table-dark", render(STREAMING, true, true, 720.0)); }

#[test]
fn streaming_table_light() { check("streaming-table-light", render(STREAMING, false, true, 720.0)); }

#[test]
fn streaming_fence_dark() { check("streaming-fence-dark", render(STREAMING_FENCE, true, true, 720.0)); }

#[test]
fn streaming_fence_light() { check("streaming-fence-light", render(STREAMING_FENCE, false, true, 720.0)); }

/// What the element tree can't show: each block's inline spans (emphasis, code, links) and the
/// built-in highlighter's tokens for the first code fence.
#[cfg(feature = "syntax")]
#[test]
fn parsed_blocks_and_highlights() {
    let blocks = parse(DOC);
    let mut out = format!("{blocks:#?}\n");
    if let Some(Block::Code(code)) = blocks.iter().find(|b| matches!(b, Block::Code(_))) {
        writeln!(out, "-- highlights (ts)").ok();
        let mut session = syntax::SyntaxSession::new(Some("ts"), code);
        session.flush();
        let mut line_hl = Vec::new();
        for line in 0..session.line_count() {
            let off = session.line_byte_offset(line).unwrap_or(0);
            let _ = session.line_highlights_into(line, &mut line_hl);
            for (range, paint) in &line_hl {
                let abs = range.start + off..range.end + off;
                writeln!(out, "{abs:?} {:?} {paint:?}", &code[abs.clone()]).ok();
            }
        }
    }
    check_ext("blocks", "txt", out);
}
