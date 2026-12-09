//! Markdown.

use super::*;

mod mermaid;

pub(super) use mermaid::*;

const MARKDOWN: &str = "# Rune markdown\n\nParagraphs take **strong**, *emphasis*, `inline code` and [links](https://rune.dev). \
Links are styled now and become clickable with rich-text spans.\n\n## Lists\n\n- First item\n- Second item with `code`\n\n\
1. One\n2. Two\n\n### Quote and rule\n\n> Quoted text sits behind a rule.\n\n---\n\n#### A muted heading\n\n```rust\nfn main() {\n    println!(\"hello\");\n}\n```\n";

pub(super) fn markdown_basic(_: &G, k: &Kit, _: &mut Vec<El>) -> El {
    col().w(560.0).child(Markdown::new(MARKDOWN).on_link(|_: &mut G, _| {}).build(k))
}

/// Every Mermaid v11 flowchart shape, four to a row.
const SHAPES: &str = concat!(
    r#"```mermaid
flowchart LR
    a1[rect] ~~~ a2(rounded) ~~~ a3([stadium]) ~~~ a4[[subproc]]
    b1[(cyl)] ~~~ b2((circle)) ~~~ b3(((dbl-circ))) ~~~ b4>odd]
    c1{diam} ~~~ c2{{he"#,
    r#"x}} ~~~ c3[/lean-r/] ~~~ c4[\lean-l\]
    d1[/trap-b\] ~~~ d2[\trap-t/] ~~~ d3@{ shape: bang, label: "bang" } ~~~ d4@{ shape: cloud, label: "cloud" }
    e1@{ shape: notch-rect, label: "card" } ~~~ e2@{ shape: hourglass, label: "collate" } ~~~ e3@{ shape: bolt, label: "com-link" } ~~~ e4@{ shape: delay, label: "delay" }
    f1@{ shape: brace, label: "comment" } ~~~ f2@{ shape: brace-r, label: "brace-r" } ~~~ f3@{ shape: braces, label: "braces" } ~~~ f4@{ shape: text, label: "text" }
    g1@{ shape: h-cyl, label: "h-cyl" } ~~~ g2@{ shape: lin-cyl, label: "lin-cyl" } ~~~ g3@{ shape: curv-trap, label: "display" } ~~~ g4@{ shape: div-rect, label: "div-rect" }
    h1@{ shape: doc, label: "doc" } ~~~ h2@{ shape: lin-doc, label: "lin-doc" } ~~~ h3@{ shape: docs, label: "docs" } ~~~ h4@{ shape: tag-doc, label: "tag-doc" }
    i1@{ shape: tri, label: "extract" } ~~~ i2@{ shape: flip-tri, label: "manual file" } ~~~ i3@{ shape: win-pane, label: "win-pane" } ~~~ i4@{ shape: lin-rect, label: "lin-rect" }
    j1@{ shape: notch-pent, label: "loop limit" } ~~~ j2@{ shape: sl-rect, label: "manual input" } ~~~ j3@{ shape: st-rect, label: "processes" } ~~~ j4@{ shape: flag, label: "paper tape" }
    k1@{ shape: bow-rect, label: "stored data" } ~~~ k2@{ shape: tag-rect, label: "tag-rect" } ~~~ k3@{ shape: sm-circ } ~~~ k4@{ shape: f-circ }
    l1@{ shape: fr-circ } ~~~ l2@{ shape: cross-circ } ~~~ l3@{ shape: fork } ~~~ l4@{ shape: icon, form: circle, label: "icon" }
```
"#,
);

/// Tables, diffs and diagrams: what an agent's answer about a code change looks like.
const WALKTHROUGH: &str = r#"## Retry with backoff

The client now retries failed requests with **exponential backoff**, capped at `max_delay`.

| Attempt | Delay | Jitter | Notes |
|:--------|------:|:------:|-------|
| 1 | 0 ms | none | first try |
| 2 | 200 ms | ±20% | after a `503` |
| 3 | 400 ms | ±20% | |
| 4 | 800 ms | ±20% | gives up after this one and reports the **last** error |

```diff
@@ -12,7 +12,9 @@ impl Client {
     pub async fn send(&self, req: Request) -> Result<Response> {
-        self.inner.send(req).await
+        retry(self.policy, || self.inner.send(req.clone()))
+            .await
+            .map_err(Error::from)
     }
```

```mermaid
flowchart LR
    A[Request] --> B{Status?}
    B -->|2xx| C([Done])
    B -->|503| D[Wait backoff]
    D --> E[(Retry budget)]
    E -.->|left| A
    E -->|spent| F[Report error]
```

```mermaid
sequenceDiagram
    autonumber
    actor U as User
    participant C as Client
    participant S as Server
    U->>+C: send(req)
    loop until success or budget spent
        C->>S: POST /items
        S--xC: 503 Unavailable
        Note right of S: overloaded
    end
    C-->>-U: Err(last error)
```
"#;

/// A table without an outline, with a dimmed header and figures that line up, and a diff whose
/// line text is tinted too.
const TABLE_STYLES: &str = "| Field | Compared |\n|---|---|\n| title | yes |\n| updatedAt | yes |\n| draft cursor | no |\n\n| Build | Files | Time | Size |\n|:--|--:|--:|--:|\n| debug | 1,204 | 41.8 s | 118.4 MB |\n| release | 1,204 | 71.0 s | 31.1 MB |\n| perf | 1,211 | 69.6 s | 33.7 MB |\n\n```diff\n@@ -3,3 +3,3 @@ fields:\n   title: compared\n-  draft: compared\n+  draft: ignored\n```\n";

pub(super) fn markdown_table_styles(_: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let style = MarkdownStyle::from_kit(k)
        .table(k.c.border_muted, rune::Color::TRANSPARENT)
        .table_outline(None)
        .table_header_text(k.c.text_muted)
        .diff_text_tint(0.5);
    col().w(560.0).child(Markdown::new(TABLE_STYLES).style(style).build(k))
}

/// Fenced code in each language family the highlighter knows.
const CODE: &str = r#"```tsx
// Loads a user, then renders their card.
export async function load(id: string): Promise<User | null> {
  const res = await fetch(`/api/users/${id}`, { method: "GET" });
  return res.ok ? res.json() : null;
}
const Card = ({ user }: Props) => <div className="card">{user.name}</div>;
```

```rust
#[derive(Debug, Clone)]
pub struct Retry<'a> { name: &'a str, attempts: u32 }

fn backoff(n: u32) -> Duration {
    Duration::from_millis(200 * 2u64.pow(n)) // capped by the caller
}
```

```python
@dataclass
class Job:
    name: str
    tries: int = 3  # per run

    def label(self) -> str:
        return f"{self.name} ×{self.tries}" if self.tries > 1 else self.name
```

```go
func (s *Server) Serve(ctx context.Context) error {
	for job := range s.queue {
		if err := job.Run(ctx); err != nil {
			return fmt.Errorf("job %q: %w", job.Name, err)
		}
	}
	return nil
}
```

```sh
# Build, then ship the release.
FEATURES=markdown cargo build --release && echo "done in $SECONDS s"
if [ -n "$TAG" ]; then gh release create "$TAG" ./target/*.tar.gz; fi
```

```sql
SELECT u.id, count(*) AS posts
FROM users u JOIN posts p ON p.user_id = u.id
WHERE u.created_at > '2026-01-01' AND p.draft = false
GROUP BY u.id ORDER BY posts DESC LIMIT 10;
```

```yaml
name: ci
on: [push, pull_request]
jobs:
  test:
    runs-on: macos-15 # Apple silicon
    timeout-minutes: 30
    steps:
      - run: cargo test --workspace
```
"#;

pub(super) fn markdown_code(_: &G, k: &Kit, _: &mut Vec<El>) -> El {
    col().w(620.0).child(Markdown::new(CODE).build(k))
}

/// Editorial prose measure, accent-tinted inline code, tighter margins, and square code/diff cards.
const STYLED_MARKDOWN: &str = r#"# Editorial measure

Top-level paragraphs stay capped at a comfortable reading width (`prose_width`) while wide fences and tables use the full column. Ordinary `inline_code_text` picks up the accent tint, whereas [`linked_code`](https://rune.dev) keeps its link colour.

## Margins and square fences

- Lists and nested code stay inside the prose measure.
- Tighter `paragraph_margin`, `heading_margin`, `list_margin`, `quote_margin` and `rule_margin` pull related sections closer.

> Quoted remarks also follow the prose cap while full-bleed blocks below span the column.

---

```rust
pub fn render(style: &MarkdownStyle, src: &str) -> El {
    Markdown::new(src).style(style.clone()).build(&Kit::neutral(false))
}
```

```diff
@@ -1,3 +1,3 @@
-let style = MarkdownStyle::from_kit(k);
+let style = MarkdownStyle::from_kit(k).prose_width(440.0).code_block_radius(0.0);
```

| Option | Effect | Scope |
|---|---|---|
| `prose_width(440.0)` | Caps top-level prose measure | Paragraphs, headings, lists, quotes |
| `inline_code_text(ink)` | Colours inline code glyphs | Plain inline code chips |
| `code_block_radius(0.0)` | Square corners on cards | Fenced code and diff blocks |
"#;

pub(super) fn markdown_styled(_: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let ink = k.c.text_accent;
    let style = MarkdownStyle::from_kit(k)
        .prose_width(440.0)
        .inline_code_bg(ink.alpha(0.12))
        .inline_code_text(ink)
        .paragraph_margin(0.0, 10.0)
        .heading_margin(1, 16.0, 8.0)
        .heading_margin(2, 16.0, 6.0)
        .list_margin(4.0, 8.0)
        .quote_margin(10.0, 10.0)
        .rule_margin(16.0, 16.0)
        .image_margin(12.0, 12.0)
        .code_block_radius(0.0)
        .table_full_width(true);
    col().w(680.0).child(Markdown::new(STYLED_MARKDOWN).style(style).on_link(|_: &mut G, _| {}).build(k))
}

pub(super) fn markdown_walkthrough(_: &G, k: &Kit, _: &mut Vec<El>) -> El {
    col().w(680.0).child(Markdown::new(WALKTHROUGH).on_link(|_: &mut G, _| {}).build(k))
}

pub(super) fn markdown_streaming(s: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let n: usize = s.picked("md-stream", "60").parse().unwrap_or(60);
    let end = MARKDOWN.char_indices().map(|(i, _)| i).nth(n).unwrap_or(MARKDOWN.len());
    col().w(560.0).gap(12.0)
        .child(
            Button::new("Stream more")
                .on_press(move |s: &mut G| {
                    s.pick.insert("md-stream".into(), (n + 40).to_string());
                })
                .build(k)
                .key("stream-more"),
        )
        .child(Markdown::new(&MARKDOWN[..end]).reveal(0.18).streaming(end < MARKDOWN.len()).build(k))
}

/// A reply streaming in a chunk a press, each ending inside markup: an open emphasis, code or
/// strike span draws styled, never its markers, and the table's header line waits to be a table
/// rather than laying out as a paragraph first. Each press also starts a block, so it draws.
const TAIL_STREAM: [&str; 5] = [
    "Open **Settings ›",
    " Appearance** and pick *Dark*.\n\n- run `theme",
    " dark`\n- then ~~restart",
    "~~ nothing\n\nChanged:\n\n| File",
    " | Change |\n|---|---|\n| theme.rs | dark |\n",
];

pub(super) fn markdown_stream_tail(s: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let n: usize = s.picked("md-tail-stream", "0").parse().unwrap_or(0);
    let src = TAIL_STREAM[..n.min(TAIL_STREAM.len())].concat();
    col().w(560.0).gap(12.0)
        .child(
            Button::new("Stream more")
                .on_press(move |s: &mut G| {
                    s.pick.insert("md-tail-stream".into(), (n + 1).to_string());
                })
                .build(k)
                .key("stream-more"),
        )
        .child(Markdown::new(src).streaming(n < TAIL_STREAM.len()).build(k))
}

/// Narrow column comparing default overflow vs `wrap_anywhere(true)` and custom `diff_frame` headers.
const WRAP_SAMPLE: &str = concat!(
    "### LongTokenHeading_0123456789abcdef0123456789abcdef\n\n",
    "Token: https://example.org/artifacts/sha256_9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08\n\n",
    "```rust\nlet digest = \"sha256_9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08\";\n```\n\n",
    "| Key | Digest |\n|---|---|\n| sha | 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08 |\n",
);

const DIFF_FRAME_SAMPLE: &str = concat!(
    "```diff\n@@ -1,2 +1,2 @@\n-let wrap = false;\n+let wrap = true;\n```\n\n",
    "```rust\nlet view = Markdown::new(src).wrap_anywhere(true).build(&kit);\n```\n\n",
    "```patch\n-old_name()\n+new_name()\n```\n",
);

pub(super) fn markdown_wrap_and_frames(_: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let c = &k.c;
    let style = MarkdownStyle::from_kit(k).table_min_column(80.0);
    let panel = |label: &str, wrap: bool| {
        col().w(240.0).gap(6.0)
            .child(caption(k, label))
            .child(col().w_full().padding(10.0).radius(k.radius.md).fill(c.layer_01).border(1.0, c.border_weak).clip_soft(k.radius.md)
                .child(Markdown::new(WRAP_SAMPLE).style(style.clone()).wrap_anywhere(wrap).build(k)))
    };
    let (hdr_font, weak, kit) = (k.ty.small_medium, c.text_weak, k.clone());
    let framed = Markdown::new(DIFF_FRAME_SAMPLE)
        .code_frame(move |card, cf| {
            let lang = cf.language.unwrap_or("text");
            col().key(format!("code-{}", cf.index)).w_full().gap(4.0)
                .child(text(format!("Code #{} ({lang})", cf.index + 1)).font(hdr_font).color(weak))
                .child(card)
        })
        .diff_frame(move |card, df| {
            let patch = df.source.to_owned();
            let lines = df.source.lines().count();
            let hdr = row().w_full().center_y().justify_between()
                .child(text(format!("Diff #{} · {lines} lines", df.index + 1)).font(kit.ty.small_medium).color(kit.c.text_base))
                .child(Button::new("Copy patch").variant(ButtonVariant::Ghost).control_size(ControlSize::Small)
                    .on_press(move |_: &mut G, tx: &mut Tx| tx.copy(&patch)).build(&kit).key(format!("copy-diff-{}", df.index)));
            col().key(format!("diff-{}", df.index)).w_full().gap(4.0).child(hdr).child(card)
        })
        .build(k);
    col().w(500.0).gap(16.0)
        .child(row().gap(16.0).child(panel("Default (clips overflow)", false)).child(panel("wrap_anywhere(true)", true)))
        .child(col().w_full().gap(6.0).child(caption(k, "Custom diff_frame + independent code_frame")).child(framed))
}
pub const SHORTCUT_SPANS: rune_knobs::Knob =
    rune_knobs::Knob::choice("Shortcut spans", &["Keycaps", "Code"], 0)
        .about("Render shortcut-only inline code spans as keycap chips or inline code boxes");

pub const SHORTCUT_KNOB_GROUPS: &[rune_knobs::Group] = &[
    rune_knobs::Group::new("Markdown", "md-shortcuts", &[SHORTCUT_SPANS]),
];

const SHORTCUTS_SAMPLE: &str = "Open `⌘⇧K › Composer chrome` to compare presets, press `⌥⌘K` to toggle live tuning, `⌘⏎` to send the prompt, or `Esc` to dismiss.";

pub(super) fn markdown_shortcuts(s: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let keycaps = s.knobs.get(&SHORTCUT_SPANS) < 0.5;
    let style = MarkdownStyle::from_kit(k)
        .inline_code_font(1.0, 530.0)
        .inline_code_pad(4.0)
        .shortcut_keycaps(keycaps);
    col()
        .key("md-shortcuts")
        .w(492.0)
        .child(Markdown::new(SHORTCUTS_SAMPLE).selectable(true).style(style).build(k))
}