//! One ```mermaid fence drawn in a Markdown column with the OpenCode theme, for stills of a
//! diagram as OpenCode (Rune) shows it. `MERMAID=diagram.mmd cargo run -p rune-kit --features
//! mermaid --example mermaid_snap -- --snap out.png --size 712x900 --scale 2`; `MERMAID_LIGHT=1`
//! draws it light.
use rune::{AppSpec, Cx, El, col};
use rune_kit::{Markdown, MarkdownStyle};

struct State {
    doc: String,
    dark: bool,
}

fn state() -> State {
    let path = rune::env::var("MERMAID").unwrap_or_default();
    let src = std::fs::read_to_string(&path).unwrap_or_else(|_| "flowchart LR\n  A[Set MERMAID] --> B[to a .mmd file]".into());
    State { doc: format!("```mermaid\n{}\n```\n", src.trim()), dark: std::env::var_os("MERMAID_LIGHT").is_none() }
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let kit = rune_theme_opencode::kit(s.dark);
    let md = Markdown::new(&s.doc).style(MarkdownStyle::from_kit(kit)).build(kit);
    col().w_full().h_full().padding(16.0).fill(kit.c.bg_base).child(md)
}

fn main() {
    rune::run(AppSpec {
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        ..AppSpec::new("Mermaid", (712.0, 900.0), state, view)
    });
}
