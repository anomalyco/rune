//! Every Mermaid story: shapes, charts, maps, graphs, data, systems and streams.

use std::fmt::Write as _;

use rune::{El, col};
use rune_kit::{Button, Kit, Markdown, MarkdownStyle};

use crate::G;
use super::SHAPES;

/// Subgraphs, every node shape, a left-to-right chart that fits, a pie chart, and an unsupported
/// diagram.
const DIAGRAMS: &str = r#"```mermaid
graph TD
    subgraph client [Client]
        UI[Web app] --> Cache[(Local cache)]
    end
    subgraph edge [Edge]
        LB{{Load balancer}} --> W1[Worker 1] & W2[Worker 2]
    end
    UI ==> LB
    W1 --> DB[(Postgres)]
    W2 --> DB
    W2 -.-> Q>Queue]
```

```mermaid
flowchart LR
    a([Stadium]) --> b[[Subroutine]] --> c((Circle)) --o d{Diamond}
    d --x e[/Lean/] <--> f[/Trapezoid\]
```

| Narrow | Table |
|---|---|
| wraps | when its column runs out of room, like this long cell does |

```mermaid
pie title Pets
    "Dogs" : 386
    "Cats" : 85
```

```mermaid
kanban
    Todo
        Write docs
```
"#;

pub(crate) fn markdown_diagrams(_: &G, k: &Kit, _: &mut Vec<El>) -> El {
    col().w(520.0).child(Markdown::new(DIAGRAMS).build(k))
}

/// What the lenient parser reads: an unclosed `[/…` label is a plain rectangle, a line that doesn't
/// read is skipped; plus a class diagram and sequence `box` groups with a `rect` band.
const LENIENT: &str = r#"```mermaid
flowchart LR
    A[List + count] --> B[/items split view]
    B --> C[Details]
    C --> D[Pause / Resume / Delete]
    C -- --> D
```

```mermaid
flowchart LR
    a[setting.some_name] --> b[run_* + /go]
    c[(store -> row)] --> d[Item.Worker]
    d --> e[/api/v2/item]
```

```mermaid
classDiagram
    direction LR
    class Shape {
        <<trait>>
        +area() f32
    }
    class Circle {
        +radius f32
    }
    class Canvas {
        +shapes Vec~Shape~
        +draw()
    }
    Shape <|.. Circle
    Canvas o-- "many" Shape : holds
```

```mermaid
sequenceDiagram
    box Front
        actor U as User
        participant A as App
    end
    box Back
        participant S as Server
    end
    U->>A: open list
    rect rgb(80, 140, 220)
        A->>+S: fetch items
        S-->>-A: 20 items
    end
    A-->>U: show list
```
"#;

pub(crate) fn markdown_lenient(_: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let style = MarkdownStyle::from_kit(k).diagram_max_width(560.0);
    col().w(560.0).child(Markdown::new(LENIENT).style(style).build(k))
}

pub(crate) fn markdown_mermaid_shapes(_: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let style = MarkdownStyle::from_kit(k).diagram_max_width(560.0);
    col().w(560.0).child(Markdown::new(SHAPES).style(style).build(k))
}

/// Sequence participant types, `create` and `destroy`, numbering from 10; and a state diagram with
/// notes, concurrent regions, a fork and join and a choice.
const FLOWS: &str = r#"```mermaid
sequenceDiagram
    autonumber 10
    participant UI@{ "type": "boundary" }
    participant Ctl@{ "type": "control" }
    participant Db@{ "type": "database" }
    participant Q@{ "type": "queue" }
    UI->>Ctl: submit
    Ctl->>Db: save
    create participant Job
    Ctl->>Job: start
    Job->>Q: enqueue
    destroy Job
    Job-->>Ctl: done
    Note over UI,Ctl: saved
```

```mermaid
stateDiagram-v2
    [*] --> Ready
    state Ready {
        [*] --> Idle
        Idle --> Typing : key
        --
        [*] --> Offline
        Offline --> Online : connect
    }
    Ready --> split
    state split <<fork>>
    split --> Save
    split --> Sync
    state merge <<join>>
    Save --> merge
    Sync --> merge
    merge --> ok
    state ok <<choice>>
    ok --> [*] : fine
    ok --> Ready : retry
    note right of Save : writes to disk
```
"#;

/// An entity-relationship diagram, a gantt chart and a pie chart.
const CHARTS: &str = r#"```mermaid
erDiagram
    CUSTOMER ||--o{ ORDER : places
    ORDER ||--|{ LINE-ITEM : contains
    PRODUCT |o..o{ LINE-ITEM : "listed in"
    CUSTOMER {
        string id PK
        string name
        string email UK "login"
    }
    ORDER {
        int id PK
        string customer FK
        date placed
    }
    LINE-ITEM {
        int qty
        decimal price
    }
```

```mermaid
gantt
    title Release 2.0
    dateFormat YYYY-MM-DD
    axisFormat %b %d
    excludes weekends
    section Build
    Design       :done, des, 2024-03-04, 4d
    Core engine  :active, core, after des, 8d
    Plugins      :plug, after des, 6d
    section Ship
    Beta         :crit, beta, after core plug, 4d
    Docs         :docs, after plug, 5d
    Release      :milestone, after beta docs, 0d
    Code freeze  :vert, 2024-03-18, 0d
```

```mermaid
pie showData title Where the time went
    "Building" : 42
    "Reviewing" : 23
    "Waiting on CI" : 18
    "Meetings" : 9
    "Other" : 4
```
"#;

pub(crate) fn markdown_mermaid_charts(_: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let style = MarkdownStyle::from_kit(k).diagram_max_width(560.0);
    col().w(560.0).child(Markdown::new(CHARTS).style(style).build(k))
}

/// A mindmap, a timeline and a user journey.
const MAPS: &str = r#"```mermaid
mindmap
  root((Rune))
    Layout
      Flex rows
      Virtual lists
      Text measure
    Motion
      Springs
      Transitions
    Platforms
      Mac
      iOS
      Web
    Diagrams
      Flowcharts
      Charts))new((
```

```mermaid
timeline
    title Shipping a release
    section Plan
        Week 1 : Scope : Design review
        Week 2 : Prototype
    section Build
        Week 3 : Core engine : Tests
        Week 4 : Plugins
    section Ship
        Week 5 : Beta : Docs
        Week 6 : Launch
```

```mermaid
journey
    title A first-time user
    section Discover
      Find the site: 4: User
      Read the docs: 3: User
    section Try
      Install: 2: User, CLI
      First build: 5: User, CLI
    section Share
      Tell a friend: 5: User
```
"#;

pub(crate) fn markdown_mermaid_maps(_: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let style = MarkdownStyle::from_kit(k).diagram_max_width(560.0);
    col().w(560.0).child(Markdown::new(MAPS).style(style).build(k))
}

/// A git graph, a short timeline and a quadrant chart.
const GIT: &str = r#"```mermaid
timeline
    title Rune
    2024 : First window
    2025 : Kit components : Motion
    2026 : Mermaid diagrams
```

```mermaid
gitGraph
    commit id: "init"
    commit id: "layout" tag: "v0.1"
    branch feature
    checkout feature
    commit id: "springs"
    commit id: "fix" type: REVERSE
    checkout main
    commit id: "docs" type: HIGHLIGHT
    merge feature id: "merge" tag: "v0.2"
    branch hotfix
    commit id: "patch"
    checkout main
    cherry-pick id: "patch"
```

```mermaid
quadrantChart
    title Reach and engagement
    x-axis Low Reach --> High Reach
    y-axis Low Engagement --> High Engagement
    quadrant-1 Expand
    quadrant-2 Promote
    quadrant-3 Re-evaluate
    quadrant-4 Improve
    Campaign A: [0.3, 0.6]
    Campaign B: [0.45, 0.23]
    Campaign C: [0.57, 0.69]
    Campaign D: [0.78, 0.34]
    Campaign E: [0.40, 0.34]
    Campaign F: [0.35, 0.78] radius: 8, color: #e8590c
```
"#;

pub(crate) fn markdown_mermaid_git(_: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let style = MarkdownStyle::from_kit(k).diagram_max_width(560.0);
    col().w(560.0).child(Markdown::new(GIT).style(style).build(k))
}

/// An XY chart, a sankey diagram and a block diagram.
const DATA: &str = r#"```mermaid
xychart-beta
    title "Frame time by build"
    x-axis [debug, release, perf, wasm]
    y-axis "Milliseconds" 0 --> 20
    bar "p50" [16.2, 6.1, 5.8, 9.4]
    line "p99" [19.1, 8.3, 7.9, 13.2]
```

```mermaid
sankey-beta
Input,Layout,40
Input,Text,25
Layout,Paint,32
Layout,Idle,8
Text,Paint,25
Paint,GPU,50
Paint,Cache,7
```

```mermaid
block-beta
    columns 3
    app["App"]:3
    view["Views"] state[("State")] motion(["Motion"])
    block:core:2
        columns 2
        layout["Layout"] text["Text"]
    end
    gpu{{"wgpu"}}
    arrow<["frames"]>(down):3
    screen["Screen"]:3
    view --> layout
    state -- "reads" --> text
```
"#;

pub(crate) fn markdown_mermaid_data(_: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let style = MarkdownStyle::from_kit(k).diagram_max_width(560.0);
    col().w(560.0).child(Markdown::new(DATA).style(style).build(k))
}

/// A requirement diagram and a C4 container diagram.
const SYSTEMS: &str = r#"```mermaid
requirementDiagram
    requirement fast_start {
    id: 1
    text: First frame in 100 ms.
    risk: high
    verifymethod: test
    }
    performanceRequirement idle {
    id: 1.1
    text: An idle window draws nothing.
    risk: medium
    verifymethod: analysis
    }
    element runtime {
    type: crate
    docref: crates/rune
    }
    fast_start - contains -> idle
    runtime - satisfies -> fast_start
    runtime - verifies -> idle
```

```mermaid
C4Container
    title Notes app
    Person(user, "Writer", "Takes notes on a laptop")
    System_Boundary(app, "Notes") {
        Container(ui, "Window", "Rust, Rune", "Draws the editor")
        Container(sync, "Sync", "Rust", "Merges edits")
        ContainerDb(db, "Store", "SQLite", "Notes and history")
    }
    System_Ext(cloud, "Cloud backup", "Keeps a copy")
    Rel(user, ui, "Types in")
    Rel(ui, sync, "Sends edits")
    Rel(sync, db, "Reads and writes", "SQL")
    Rel(sync, cloud, "Uploads", "HTTPS")
```
"#;

pub(crate) fn markdown_mermaid_systems(_: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let style = MarkdownStyle::from_kit(k).diagram_max_width(560.0);
    col().w(560.0).child(Markdown::new(SYSTEMS).style(style).build(k))
}

pub(crate) fn markdown_mermaid_flows(_: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let style = MarkdownStyle::from_kit(k).diagram_max_width(560.0);
    col().w(560.0).child(Markdown::new(FLOWS).style(style).build(k))
}

/// A state diagram for hover: pointing at an edge or its label lights both.
const HOVER: &str = r#"```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Loading : fetch
    Loading --> Ready : 200 OK
    Loading --> Failed : error
    Failed --> Loading : retry
    Ready --> [*]
```
"#;

pub(crate) fn markdown_mermaid_hover(_: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let style = MarkdownStyle::from_kit(k).diagram_max_width(560.0);
    col().w(560.0).child(Markdown::new(HOVER).style(style).build(k))
}

/// A wide build plan: four subgraphs whose ranks interleave, fourteen classDef-tinted nodes, and
/// edges that fan out of one node into another subgraph.
fn plan_markdown() -> String {
    // Joined at compile time: one copy of a static string, no runtime formatting.
    concat!(
        "```mermaid\n",
        include_str!("../../../../../crates/rune-mermaid/fixtures/plan.mmd"),
        "```\n"
    )
    .to_owned()
}

/// The plan in a reply-wide column that fits any diagram whole, as a chat app shows it.
pub(crate) fn markdown_mermaid_plan(_: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let style = MarkdownStyle::from_kit(k).diagram_max_width(680.0).diagram_min_scale(0.0);
    col().w(680.0).child(Markdown::new(plan_markdown()).style(style).build(k))
}

/// [`markdown_mermaid_plan`] magnified 3×, as a lightbox shows it to read.
pub(crate) fn markdown_mermaid_plan_zoomed(g: &G, k: &Kit, o: &mut Vec<El>) -> El {
    col().w(680.0).origin(0.0, 0.0).scale(3.0).child(markdown_mermaid_plan(g, k, o))
}

/// A 210-node, 209-edge (419-item) flowchart that falls back at the default 400-item cap and
/// renders via [`MarkdownStyle::diagram_max_items`].
pub(crate) fn markdown_mermaid_large(s: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let raised = s.picked("md-mermaid-cap", "1000") == "1000";
    let mut md = String::with_capacity(64 + 209 * 36);
    md.push_str("```mermaid\nflowchart TD\n");
    for i in 0..209 {
        writeln!(md, "  N{i}[Step {i}] --> N{}[Step {}]", i + 1, i + 1).ok();
    }
    md.push_str("```\n");
    let mut style = MarkdownStyle::from_kit(k).diagram_max_width(680.0);
    if raised {
        style = style.diagram_max_items(1_000);
    }
    let label = if raised { "Cap: 1,000 (click for default 400)" } else { "Cap: 400 default (click for 1,000)" };
    col().w(680.0).gap(12.0)
        .child(Button::new(label).on_press(move |s: &mut G| {
            s.pick.insert("md-mermaid-cap".into(), if raised { "400" } else { "1000" }.into());
        }).build(k).key("toggle-cap"))
        .child(Markdown::new(md).style(style).build(k))
}

/// A reply streaming in with a flowchart and a sequence diagram: each "Stream more" adds lines up
/// to the next one that draws something (a fence, its header or a blank line draws nothing).
const DIAGRAM_STREAM: &str = r#"Here's the flow:

```mermaid
flowchart LR
    A[Request] --> B{Cached?}
    B -->|yes| C[Serve]
    B -->|no| D[Fetch]
    D --> E[(Store)]
    E --> C
```

And who talks to whom:

```mermaid
sequenceDiagram
    participant U as User
    participant A as App
    participant S as Server
    U->>A: Open
    A->>S: GET /items
    S-->>A: 200 OK
    A-->>U: Show list
```
"#;

pub(crate) fn markdown_mermaid_streaming(s: &G, k: &Kit, _: &mut Vec<El>) -> El {
    let end: usize = s.picked("md-diagram-stream", "0").parse().unwrap_or(0).min(DIAGRAM_STREAM.len());
    let style = MarkdownStyle::from_kit(k).diagram_max_width(560.0);
    col().w(560.0).gap(12.0)
        .child(
            Button::new("Stream more")
                .on_press(move |s: &mut G| {
                    s.pick.insert("md-diagram-stream".into(), next_drawn_line(DIAGRAM_STREAM, end).to_string());
                })
                .build(k)
                .key("stream-more"),
        )
        .child(Markdown::new(&DIAGRAM_STREAM[..end]).style(style).streaming(end < DIAGRAM_STREAM.len()).build(k))
}

/// The end of the first line after `from` that draws something, taking any quiet lines before it
/// (and the quiet lines that end the reply, so the last press also closes its fence).
fn next_drawn_line(src: &str, from: usize) -> usize {
    let quiet = |line: &str| {
        let t = line.trim();
        t.is_empty() || t.starts_with("```") || t == "flowchart LR" || t == "sequenceDiagram"
    };
    let mut at = from;
    for line in src[from..].split_inclusive('\n') {
        at += line.len();
        if !quiet(line) {
            break;
        }
    }
    if src[at..].split_inclusive('\n').all(quiet) { src.len() } else { at }
}

