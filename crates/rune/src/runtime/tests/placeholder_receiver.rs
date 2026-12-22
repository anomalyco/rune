#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::runtime::motion::flights::VisibleRect;
use crate::runtime::paint::cache_layer::RasterPhase;
use crate::{Color, Cx, El, Env, Ime, ScrollSpec, TextEdit, TextStyle, col, el, text, text_input};

mod caret;

/// A draft editor whose card is matched to the docked card it becomes, plus an unrelated card
/// with an empty editor of its own (the same leaf key) to catch a guard that leaks across the window.
struct App {
    sent: bool,
    draft: TextEdit,
    receiver: TextEdit,
    other: TextEdit,
    /// The docked card holds an editor only when the transfer can receive there.
    docked_has_editor: bool,
    /// Mounts the launched destination bubble when true.
    mount_bubble: bool,
}

impl Default for App {
    fn default() -> Self {
        Self {
            sent: false,
            draft: TextEdit::new("draft body"),
            receiver: TextEdit::default(),
            other: TextEdit::default(),
            docked_has_editor: true,
            mount_bubble: true,
        }
    }
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    let style = TextStyle::new(14.0, 400.0);
    let mut root = col().key("root").size(400.0, 500.0);
    if !s.sent {
        root = root.child(
            col().key("draft-card").matched("card").w_full().h(120.0).child(
                text_input(&s.draft, style)
                    .key("editor")
                    .size(300.0, 40.0)
                    .placeholder("Ask…", Color::WHITE)
                    .on_edit(|s: &mut App| &mut s.draft),
            ),
        );
    } else {
        let mut docked = col().key("docked-card").matched("card").w_full().h(120.0).gap(16.0);
        if s.docked_has_editor {
            docked = docked.child(
                text_input(&s.receiver, style)
                    .key("editor")
                    .size(300.0, 40.0)
                    .placeholder("Ask…", Color::WHITE)
                    .on_edit(|s: &mut App| &mut s.receiver),
            );
        }
        if s.mount_bubble {
            docked = docked.child(
                el().key("bubble")
                    .w(200.0)
                    .h(40.0)
                    .fill(Color::WHITE)
                    .child(text("draft body").font(style).color(Color::BLACK)),
            );
        }
        root = root.child(docked);
    }
    root.child(
        col().key("other-card").w_full().h(120.0).child(
            text_input(&s.other, style)
                .key("editor")
                .size(300.0, 40.0)
                .placeholder("Elsewhere", Color::WHITE)
                .on_edit(|s: &mut App| &mut s.other),
        ),
    )
}

fn runtime() -> Runtime<App> {
    let mut rt = Runtime::new(App::default(), view, (400.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.0);
    rt
}

fn node<S>(rt: &Runtime<S>, suffix: &str) -> NodeId {
    rt.tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.path.as_str().ends_with(suffix))
        .unwrap_or_else(|| panic!("{suffix} not in tree"))
        .id
}

/// Glyphs painted inside `node`'s drawn rect, in this window's instances.
fn glyphs_in<S>(rt: &Runtime<S>, node: NodeId) -> usize {
    let i = rt.tree.slot_of_id(node).unwrap();
    let r = rt.paint.drawn[i];
    let s = rt.env.scale;
    let [x0, y0, x1, y1] = [r[0] * s, r[1] * s, (r[0] + r[2]) * s, (r[1] + r[3]) * s];
    rt.instances
        .iter()
        .filter(|q| {
            q.kind() == Some(crate::render::Kind::Glyph)
                && q.rect[0] + q.rect[2] > x0
                && q.rect[0] < x1
                && q.rect[1] + q.rect[3] > y0
                && q.rect[1] < y1
        })
        .count()
}

fn max_white_glyph_alpha_in<S>(rt: &Runtime<S>, node: NodeId) -> f32 {
    let i = rt.tree.slot_of_id(node).unwrap();
    let r = rt.paint.drawn[i];
    let s = rt.env.scale;
    let [x0, y0, x1, y1] = [r[0] * s, r[1] * s, (r[0] + r[2]) * s, (r[1] + r[3]) * s];
    rt.instances
        .iter()
        .filter(|q| {
            q.kind() == Some(crate::render::Kind::Glyph)
                && q.fill[0] > 0.0
                && q.rect[0] + q.rect[2] > x0
                && q.rect[0] < x1
                && q.rect[1] + q.rect[3] > y0
                && q.rect[1] < y1
        })
        .map(|q| q.fill[3])
        .fold(0.0_f32, f32::max)
}

fn send(rt: &mut Runtime<App>) {
    rt.update(|s, tx| {
        s.sent = true;
        tx.launch("draft-card/editor", "docked-card/bubble");
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn a_matched_card_transfer_moves_the_placeholder_guard_to_the_receiving_editor() {
    let mut rt = runtime();
    let source = node(&rt, "draft-card/editor");
    send(&mut rt);
    let receiver = node(&rt, "docked-card/editor");
    assert!(rt.tree.slot_of_id(source).is_none(), "the draft editor left with its card");
    let launches = rt.motion.launches();
    assert!(launches.holds_placeholder(), "the launch must take off and bind a guard");
    assert_eq!(
        launches.placeholder_bound_to(receiver),
        Some(source),
        "the guard followed the card to the receiving editor, still owned by the old input (on source: {:?})",
        launches.placeholder_bound_to(source)
    );
    assert_eq!(launches.placeholder_alpha(receiver, rt.t, false), 0.0, "the docked editor's placeholder waits for the text");
    assert_eq!(launches.placeholder_alpha(source, rt.t, false), 1.0, "nothing is hidden on the gone input");

    let mut saw_zero_glyphs = false;
    let mut saw_mid_fade = false;
    for _ in 0..180 {
        let anim = rt.frame(1.0 / 120.0);
        let receiver = node(&rt, "docked-card/editor");
        let alpha = rt.motion.launches().placeholder_alpha(receiver, rt.t, false);
        if glyphs_in(&rt, receiver) == 0 {
            saw_zero_glyphs = true;
        }
        if alpha > 0.0 && alpha < 1.0 {
            saw_mid_fade = true;
        }
        if !anim {
            break;
        }
    }
    let receiver = node(&rt, "docked-card/editor");
    assert!(saw_zero_glyphs, "receiving editor draws 0 placeholder glyphs while guarded");
    assert!(saw_mid_fade, "receiving placeholder smoothsteps back in once clear");
    assert_eq!(rt.motion.launches().placeholder_alpha(receiver, rt.t, false), 1.0);
    assert!(glyphs_in(&rt, receiver) > 0, "receiving placeholder glyphs draw once settled");
    assert!(!rt.motion.launches().holds_placeholder(), "completed fade is forgotten at settle");
    assert!(!rt.frame(1.0 / 120.0), "settled window rests at 0 Hz");
}

#[test]
fn an_unpaired_editor_with_the_same_leaf_key_is_never_hidden() {
    let mut rt = runtime();
    assert!(rt.state.other.text.is_empty(), "scoping, not non-empty text, must protect the other editor");
    let source = node(&rt, "draft-card/editor");
    rt.update(|s, tx| {
        s.sent = true;
        s.docked_has_editor = false;
        tx.launch("draft-card/editor", "docked-card/bubble");
    });
    rt.frame(1.0 / 60.0);
    let other = node(&rt, "other-card/editor");
    assert!(rt.tree.slot_of_id(source).is_none());
    let launches = rt.motion.launches();
    assert_eq!(launches.placeholder_bound_to(other), None, "a bare leaf key elsewhere never receives the guard");
    assert_eq!(launches.placeholder_alpha(other, rt.t, false), 1.0);
    assert!(glyphs_in(&rt, other) > 0, "the unpaired empty editor still paints its placeholder");
}

#[test]
fn live_typing_in_the_receiving_editor_is_left_alone_and_still_draws() {
    let mut rt = runtime();
    rt.update(|s, tx| {
        s.sent = true;
        s.receiver = TextEdit::new("already typing");
        tx.launch("draft-card/editor", "docked-card/bubble");
    });
    rt.frame(1.0 / 60.0);
    let receiver = node(&rt, "docked-card/editor");
    assert_eq!(rt.state.receiver.text, "already typing");
    assert_eq!(rt.motion.launches().placeholder_alpha(receiver, rt.t, false), 1.0, "typed text is not a placeholder");
    assert!(glyphs_in(&rt, receiver) > 0, "the typed text still draws");
}

#[test]
fn an_ime_composition_in_the_receiving_editor_is_never_hidden() {
    let mut rt = runtime();
    send(&mut rt);
    let receiver = node(&rt, "docked-card/editor");
    assert!(rt.motion.launches().holds_placeholder(), "the launch must take off before the composition");
    assert_eq!(rt.motion.launches().placeholder_alpha(receiver, rt.t, false), 0.0);
    let path = rt.tree.node(rt.tree.slot_of_id(receiver).unwrap()).path.to_string();
    rt.set_focus(Some(path), true);
    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    assert_eq!(rt.state.receiver.preedit(), Some(("か", Some((0, 3)))));
    assert_eq!(rt.motion.launches().placeholder_alpha(receiver, rt.t, false), 0.0, "the placeholder waits, not the composition");
    assert!(glyphs_in(&rt, receiver) > 0, "the IME composition still draws");
}

#[test]
fn reduced_motion_and_instant_commits_leave_every_placeholder_whole() {
    // Reduced motion: the launch is never asked and the guard never binds.
    let mut rt = Runtime::new(App::default(), view, (400.0, 500.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.sent = true;
        tx.launch("draft-card/editor", "docked-card/bubble");
    });
    rt.frame(0.0);
    let receiver = node(&rt, "docked-card/editor");
    assert!(!rt.motion.launches().holds_placeholder(), "reduced motion never holds a placeholder");
    assert_eq!(rt.motion.launches().placeholder_alpha(receiver, rt.t, true), 1.0);

    // An instant commit misses the launch, so no guard outlives the commit.
    let mut rt = runtime();
    rt.update(|s, tx| {
        s.sent = true;
        tx.instant();
        tx.launch("draft-card/editor", "docked-card/bubble");
    });
    rt.frame(0.0);
    let receiver = node(&rt, "docked-card/editor");
    assert!(!rt.motion.launches().holds_placeholder(), "an instant commit never binds");
    assert_eq!(rt.motion.launches().placeholder_alpha(receiver, rt.t, false), 1.0);
}

#[test]
fn mid_flight_settle_and_release_hidden_clear_placeholder_guard_immediately() {
    // (a) Mid-flight `tx.settle()` clears `recent_sources` before `build()` so the settled frame
    //     immediately paints the placeholder at `alpha == 1.0` and rests at 0 Hz.
    let mut rt = runtime();
    send(&mut rt);
    let receiver = node(&rt, "docked-card/editor");
    assert!(rt.motion.launches().holds_placeholder());
    assert_eq!(rt.motion.launches().placeholder_alpha(receiver, rt.t, false), 0.0);
    rt.update(|_, tx| tx.settle());
    assert!(!rt.frame(1.0 / 60.0), "settle commit must rest at 0 Hz immediately");
    let receiver = node(&rt, "docked-card/editor");
    assert!(!rt.motion.launches().holds_placeholder(), "settle clears recent_sources");
    assert_eq!(rt.motion.launches().placeholder_alpha(receiver, rt.t, false), 1.0);
    assert!(glyphs_in(&rt, receiver) > 0, "settled frame already painted placeholder glyphs");

    // `release_hidden` also clears `recent_sources` so a hidden window retains no stale guard.
    let mut rt = runtime();
    send(&mut rt);
    assert!(rt.motion.launches().holds_placeholder());
    rt.core_mut().release_hidden();
    assert!(!rt.motion.launches().holds_placeholder(), "release_hidden clears recent_sources");
}

#[test]
fn mid_flight_reduced_motion_clears_recent_sources_without_leaking() {
    let mut rt = runtime();
    send(&mut rt);
    let receiver = node(&rt, "docked-card/editor");
    assert!(rt.motion.launches().holds_placeholder());
    assert_eq!(rt.motion.launches().placeholder_alpha(receiver, rt.t, false), 0.0);

    rt.set_system_reduced_motion(true);
    rt.frame(1.0 / 60.0);
    let receiver = node(&rt, "docked-card/editor");
    assert!(!rt.motion.launches().holds_placeholder(), "recent_sources cleared under reduced motion");
    assert_eq!(rt.motion.launches().placeholder_alpha(receiver, rt.t, rt.reduced_motion()), 1.0);
    assert!(glyphs_in(&rt, receiver) > 0, "placeholder draws immediately under reduced motion");

    // Turning reduced motion back off immediately (at t < 0.05 s) must not uncover a leaked guard.
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    let receiver = node(&rt, "docked-card/editor");
    assert!(!rt.motion.launches().holds_placeholder());
    assert_eq!(rt.motion.launches().placeholder_alpha(receiver, rt.t, false), 1.0);
    assert!(glyphs_in(&rt, receiver) > 0);
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert!(!rt.frame(1.0 / 60.0), "rests at 0 Hz once fill crossfade finishes");
}

#[test]
fn rollback_and_missing_target_leave_no_stale_placeholder_guard() {
    // Missing target: the launch misses at commit and never hides the receiving placeholder.
    let mut rt = runtime();
    rt.update(|s, tx| {
        s.sent = true;
        s.mount_bubble = false;
        tx.launch("draft-card/editor", "docked-card/bubble");
    });
    rt.frame(1.0 / 60.0);
    let receiver = node(&rt, "docked-card/editor");
    assert!(!rt.motion.launches().holds_placeholder(), "a missed launch never commits a guard");
    assert_eq!(rt.motion.launches().placeholder_alpha(receiver, rt.t, false), 1.0);
    assert!(glyphs_in(&rt, receiver) > 0, "the docked placeholder paints immediately on miss");

    // Mid-flight rollback back to the draft view leaves the draft editor's placeholder whole and
    // drops the vanished receiver's binding once the flight finishes exiting.
    let mut rt = runtime();
    send(&mut rt);
    rt.update(|s, _| {
        s.sent = false;
        s.draft = TextEdit::default();
    });
    rt.frame(1.0 / 60.0);
    let restored_draft = node(&rt, "draft-card/editor");
    assert_eq!(rt.motion.launches().placeholder_alpha(restored_draft, rt.t, false), 1.0);
    assert!(glyphs_in(&rt, restored_draft) > 0, "rolled-back empty draft shows its placeholder");
    for _ in 0..90 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert!(!rt.motion.launches().holds_placeholder(), "stale binding is dropped after settle");
}

#[test]
fn nested_composer_with_inert_sibling_anchor_and_outer_shell_scopes_to_paired_card() {
    struct NestedApp {
        sent: bool,
        draft_has_prompt: bool,
        docked_has_prompt: bool,
        docked_collapsed_empty: bool,
        draft: TextEdit,
        docked: TextEdit,
        sibling: TextEdit,
    }

    fn composer_card(
        s_edit: &TextEdit,
        is_dest: bool,
        has_prompt: bool,
        collapsed_empty: bool,
        edit_fn: fn(&mut NestedApp) -> &mut TextEdit,
    ) -> El {
        let card = col().key("composer").matched("composer").w_full().h(96.0);
        if collapsed_empty {
            return card;
        }
        let style = TextStyle::new(14.0, 400.0);
        let anchor = (!is_dest).then(|| {
            el().key("editor-flight-anchor")
                .inert()
                .h(44.0)
                .matched("composer/editor")
        });
        let mut editor = col().key("editor").w_full().children(anchor);
        if has_prompt {
            // Unkeyed scroll viewport wrapper between `editor` and `prompt-clip/prompt`,
            // mirroring `session-view`'s `scroller("editor-scroll")` hierarchy.
            editor = editor.child(
                col().key("editor-scroll").w_full().child(
                    col().w_full().child(
                        col().key("editor-pad").w_full().child(
                            col().key("prompt-clip").w_full().child(
                                text_input(s_edit, style)
                                    .key("prompt")
                                    .label("Prompt")
                                    .size(280.0, 44.0)
                                    .placeholder("Add follow-up", Color::WHITE)
                                    .on_edit(edit_fn),
                            ),
                        ),
                    ),
                ),
            );
        }
        let editor = if is_dest { editor.matched("composer/editor") } else { editor };
        card.child(editor)
    }

    fn nested_view(s: &NestedApp, _: &mut Cx<NestedApp>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        let main = if !s.sent {
            col()
                .key("draft-page")
                .w_full()
                .children(s.draft_has_prompt.then(|| {
                    el().key("return-bubble")
                        .size(200.0, 40.0)
                        .child(text("hello").font(style).color(Color::WHITE))
                }))
                .child(composer_card(&s.draft, false, s.draft_has_prompt, false, |s| &mut s.draft))
        } else {
            col()
                .key("session-page")
                .w_full()
                .child(
                    el().key("bubble")
                        .size(200.0, 40.0)
                        .child(text("hello").font(style).color(Color::WHITE)),
                )
                .child(composer_card(
                    &s.docked,
                    true,
                    s.docked_has_prompt,
                    s.docked_collapsed_empty,
                    |s| &mut s.docked,
                ))
        };
        // Outer matched shell containing an unkeyed sibling card with the same relative inner
        // `prompt` path, catching any receiver lookup that climbs out of a real paired card.
        col()
            .key("shell")
            .matched("shell")
            .size(400.0, 500.0)
            .child(main)
            .child(
                col().w_full().child(
                    col().key("editor").w_full().child(
                        col().key("editor-scroll").w_full().child(
                            col().w_full().child(
                                col().key("editor-pad").w_full().child(
                                    col().key("prompt-clip").w_full().child(
                                        text_input(&s.sibling, style)
                                            .key("prompt")
                                            .label("Sibling prompt")
                                            .size(280.0, 44.0)
                                            .placeholder("Sibling", Color::WHITE)
                                            .on_edit(|s: &mut NestedApp| &mut s.sibling),
                                    ),
                                ),
                            ),
                        ),
                    ),
                ),
            )
    }

    let make = |sent, draft_has_prompt, docked_has_prompt, docked_collapsed_empty| {
        let mut rt = Runtime::new(
            NestedApp {
                sent,
                draft_has_prompt,
                docked_has_prompt,
                docked_collapsed_empty,
                draft: if sent { TextEdit::default() } else { TextEdit::new("hello") },
                docked: if sent { TextEdit::new("hello") } else { TextEdit::default() },
                sibling: TextEdit::default(),
            },
            nested_view,
            (400.0, 500.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(0.0);
        rt
    };

    // 1. Draft -> docked transfers across the card despite the inert sibling `composer/editor`
    //    anchor and unkeyed scroll wrapper, without touching the sibling editor.
    let mut rt = make(false, true, true, false);
    rt.update(|s, tx| {
        s.sent = true;
        tx.launch("composer/editor/editor-scroll/editor-pad/prompt-clip/prompt", "session-page/bubble");
    });
    rt.frame(1.0 / 60.0);
    let docked_prompt = node(&rt, "session-page/composer/editor/editor-scroll/#0/editor-pad/prompt-clip/prompt");
    let sibling_prompt = node(&rt, "shell/#1/editor/editor-scroll/#0/editor-pad/prompt-clip/prompt");
    assert_eq!(rt.motion.launches().placeholder_alpha(docked_prompt, rt.t, false), 0.0);
    assert_eq!(rt.motion.launches().placeholder_alpha(sibling_prompt, rt.t, false), 1.0);

    // 2. When the paired docked card omits its prompt (or collapses to 0 children!), the lookup
    //    stops at the non-inert paired card and never climbs out to `shell`.
    for collapsed_empty in [false, true] {
        let mut rt = make(false, true, false, collapsed_empty);
        rt.update(|s, tx| {
            s.sent = true;
            tx.launch("composer/editor/editor-scroll/editor-pad/prompt-clip/prompt", "session-page/bubble");
        });
        rt.frame(1.0 / 60.0);
        let sibling_prompt = node(&rt, "shell/#1/editor/editor-scroll/#0/editor-pad/prompt-clip/prompt");
        assert_eq!(rt.motion.launches().placeholder_bound_to(sibling_prompt), None);
        assert_eq!(rt.motion.launches().placeholder_alpha(sibling_prompt, rt.t, false), 1.0);
        assert!(glyphs_in(&rt, sibling_prompt) > 0);
    }

    // 3. Docked -> draft climbs past the childless `.inert()` `editor-flight-anchor` into its
    //    host `editor` container, and still refuses to escape into `shell` if draft omits `prompt`.
    let mut rt = make(true, true, true, false);
    rt.update(|s, tx| {
        s.sent = false;
        tx.launch("composer/editor/editor-scroll/editor-pad/prompt-clip/prompt", "draft-page/return-bubble");
    });
    rt.frame(1.0 / 60.0);
    let draft_prompt = node(&rt, "draft-page/composer/editor/editor-scroll/#0/editor-pad/prompt-clip/prompt");
    let sibling_prompt = node(&rt, "shell/#1/editor/editor-scroll/#0/editor-pad/prompt-clip/prompt");
    assert_eq!(rt.motion.launches().placeholder_alpha(draft_prompt, rt.t, false), 0.0);
    assert_eq!(rt.motion.launches().placeholder_alpha(sibling_prompt, rt.t, false), 1.0);

    let mut rt = make(true, false, true, false);
    rt.update(|s, tx| {
        s.sent = false;
        s.draft_has_prompt = false;
        tx.launch("composer/editor/editor-scroll/editor-pad/prompt-clip/prompt", "shell/#1/editor");
    });
    rt.frame(1.0 / 60.0);
    let sibling_prompt = node(&rt, "shell/#1/editor/editor-scroll/#0/editor-pad/prompt-clip/prompt");
    assert_eq!(rt.motion.launches().placeholder_bound_to(sibling_prompt), None);
    assert!(glyphs_in(&rt, sibling_prompt) > 0);
}

#[test]
fn direct_matched_input_and_mid_flight_card_rematch_carry_placeholder_guard() {
    // 1. Direct `El::matched` on the `text_input` itself (`from == source` in `pairs`).
    struct DirectApp {
        sent: bool,
        draft: TextEdit,
        docked: TextEdit,
    }
    fn direct_view(s: &DirectApp, _: &mut Cx<DirectApp>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        let mut root = col().key("root").size(400.0, 300.0).gap(80.0);
        if !s.sent {
            root = root.child(
                text_input(&s.draft, style)
                    .key("draft-input")
                    .label("Draft")
                    .matched("direct-input")
                    .size(280.0, 40.0)
                    .placeholder("Ask…", Color::WHITE)
                    .on_edit(|s: &mut DirectApp| &mut s.draft),
            );
        } else {
            root = root
                .child(
                    text_input(&s.docked, style)
                        .key("docked-input")
                        .label("Docked")
                        .matched("direct-input")
                        .size(280.0, 40.0)
                        .placeholder("Ask…", Color::WHITE)
                        .on_edit(|s: &mut DirectApp| &mut s.docked),
                )
                .child(
                    el().key("bubble")
                        .size(200.0, 40.0)
                        .child(text("direct text").font(style).color(Color::WHITE)),
                );
        }
        root
    }

    let mut rt = Runtime::new(
        DirectApp { sent: false, draft: TextEdit::new("direct text"), docked: TextEdit::default() },
        direct_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(0.0);
    let draft_id = node(&rt, "draft-input");
    rt.update(|s, tx| {
        s.sent = true;
        tx.launch("draft-input", "bubble");
    });
    rt.frame(1.0 / 60.0);
    let docked_id = node(&rt, "docked-input");
    assert_eq!(rt.motion.launches().placeholder_bound_to(docked_id), Some(draft_id));
    assert_eq!(rt.motion.launches().placeholder_alpha(docked_id, rt.t, false), 0.0);
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert_eq!(rt.motion.launches().placeholder_alpha(docked_id, rt.t, false), 1.0);
    assert!(glyphs_in(&rt, docked_id) > 0);
    assert!(!rt.motion.launches().holds_placeholder());

    // 2. Mid-flight card re-match (`draft -> docked-a -> docked-b`) while the launched bubble
    //    stays live in `tree.node_index`.
    #[derive(Clone, Copy, PartialEq)]
    enum Stage {
        Draft,
        DockedA,
        DockedB,
    }
    struct RematchApp {
        stage: Stage,
        draft: TextEdit,
        docked_a: TextEdit,
        docked_b: TextEdit,
    }
    fn rematch_view(s: &RematchApp, _: &mut Cx<RematchApp>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        let timeline = col().key("timeline").size(400.0, 200.0).children(
            (s.stage != Stage::Draft).then(|| {
                el().key("bubble")
                    .size(220.0, 40.0)
                    .child(text("chained handoff").font(style).color(Color::WHITE))
            }),
        );
        let card = match s.stage {
            Stage::Draft => col().key("draft").matched("card").w_full().h(80.0).child(
                text_input(&s.draft, style)
                    .key("editor")
                    .label("Draft")
                    .size(300.0, 40.0)
                    .placeholder("Ask…", Color::WHITE)
                    .on_edit(|s: &mut RematchApp| &mut s.draft),
            ),
            Stage::DockedA => col().key("docked-a").matched("card").w_full().h(80.0).child(
                text_input(&s.docked_a, style)
                    .key("editor")
                    .label("Docked A")
                    .size(300.0, 40.0)
                    .placeholder("Ask…", Color::WHITE)
                    .on_edit(|s: &mut RematchApp| &mut s.docked_a),
            ),
            Stage::DockedB => col().key("docked-b").matched("card").w_full().h(80.0).child(
                text_input(&s.docked_b, style)
                    .key("editor")
                    .label("Docked B")
                    .size(300.0, 40.0)
                    .placeholder("Ask…", Color::WHITE)
                    .on_edit(|s: &mut RematchApp| &mut s.docked_b),
            ),
        };
        col().key("root").size(400.0, 320.0).child(timeline).child(card)
    }

    let mut rt = Runtime::new(
        RematchApp {
            stage: Stage::Draft,
            draft: TextEdit::new("chained handoff"),
            docked_a: TextEdit::default(),
            docked_b: TextEdit::default(),
        },
        rematch_view,
        (400.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(0.0);
    let draft_editor = node(&rt, "draft/editor");
    rt.update(|s, tx| {
        s.stage = Stage::DockedA;
        tx.launch("draft/editor", "timeline/bubble");
    });
    rt.frame(1.0 / 120.0);
    let bubble_id = node(&rt, "timeline/bubble");
    let docked_a_editor = node(&rt, "docked-a/editor");
    assert!(rt.motion.launches().flying(bubble_id));
    assert_eq!(rt.motion.launches().placeholder_bound_to(docked_a_editor), Some(draft_editor));

    // Re-match the card mid-flight while `timeline/bubble` is still airborne and mounted.
    rt.update(|s, _| s.stage = Stage::DockedB);
    rt.frame(1.0 / 120.0);
    let docked_b_editor = node(&rt, "docked-b/editor");
    assert!(rt.motion.launches().flying(bubble_id), "bubble stays airborne across card re-match");
    assert_eq!(
        rt.motion.launches().placeholder_bound_to(docked_b_editor),
        Some(draft_editor),
        "active guard re-binds from docked-a/editor to docked-b/editor"
    );
    assert_eq!(rt.motion.launches().placeholder_alpha(docked_b_editor, rt.t, false), 0.0);
    for _ in 0..180 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }
    assert_eq!(rt.motion.launches().placeholder_alpha(docked_b_editor, rt.t, false), 1.0);
    assert!(glyphs_in(&rt, docked_b_editor) > 0);
    assert!(!rt.motion.launches().holds_placeholder());
    assert!(!rt.frame(1.0 / 120.0));
}

#[test]
fn airborne_launch_into_clipped_timeline_above_dock_holds_placeholder_until_clear() {
    struct DockApp {
        messages: usize,
        draft: TextEdit,
    }

    fn dock_view(s: &DockApp, _: &mut Cx<DockApp>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        // Clipped scroll timeline (`y = 0..360`) sitting directly above `composer-dock`
        // (`y = 360..460`): an airborne launch from the dock starts at `y >= 372`, completely
        // below the timeline's own parent clip (`360`), and lifts across the seam.
        let timeline = col()
            .key("timeline")
            .size(400.0, 360.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..s.messages).map(|i| {
                el().key(format!("u-{i}"))
                    .size(240.0, 40.0)
                    .child(text("launched prompt").font(style).color(Color::WHITE))
            }));
        let dock = col().key("composer-dock").size(400.0, 100.0).pt(12.0).child(
            text_input(&s.draft, style)
                .key("prompt")
                .label("Prompt")
                .size(320.0, 40.0)
                .placeholder("Add follow-up", Color::WHITE)
                .on_edit(|s: &mut DockApp| &mut s.draft),
        );
        col().key("root").size(400.0, 460.0).child(timeline).child(dock)
    }

    let mut rt = Runtime::new(
        DockApp { messages: 0, draft: TextEdit::new("launched prompt") },
        dock_view,
        (400.0, 460.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.messages = 1;
        s.draft = TextEdit::default();
        tx.launch("composer-dock/prompt", "timeline/u-0");
    });

    let mut saw_below_seam_overlap = false;
    let mut saw_mid_fade = false;

    for _ in 0..120 {
        let anim = rt.frame(1.0 / 120.0);
        let prompt_id = node(&rt, "composer-dock/prompt");
        let bubble_id = node(&rt, "timeline/u-0");
        let bubble = rt.core().visible_node_rect(bubble_id).rect().expect("bubble visible");
        let editor = rt.core().visible_node_rect(prompt_id).rect().expect("editor visible");
        let alpha = rt.motion.launches().placeholder_alpha(prompt_id, rt.t, false);
        let overlaps_4pt = rt.motion.launches().flying(bubble_id)
            && bubble[0] < editor[2] + 4.0
            && bubble[2] > editor[0] - 4.0
            && bubble[1] < editor[3] + 4.0
            && bubble[3] > editor[1] - 4.0;
        if overlaps_4pt {
            if bubble[3] > 360.0 {
                saw_below_seam_overlap = true;
            }
            assert_eq!(
                alpha, 0.0,
                "placeholder must stay strictly 0 while lifted bubble {bubble:?} is within 4 pt of editor {editor:?}",
            );
        }
        if alpha > 0.0 && alpha < 1.0 {
            saw_mid_fade = true;
        }
        if !anim {
            break;
        }
    }

    let prompt_id = node(&rt, "composer-dock/prompt");
    assert!(saw_below_seam_overlap, "airborne bubble must report unclipped rect below timeline's 360 pt seam");
    assert!(saw_mid_fade, "placeholder must smoothstep back in over 120 ms once clear");
    assert_eq!(rt.motion.launches().placeholder_alpha(prompt_id, rt.t, false), 1.0);
    assert!(glyphs_in(&rt, prompt_id) > 0, "placeholder glyphs draw at rest");
    assert!(!rt.frame(1.0 / 120.0), "window drains cleanly to 0 Hz idle after fade finishes");
}

#[test]
fn airborne_bubble_clipped_out_above_top_seam_never_snaps_fading_placeholder_back_to_zero() {
    struct TopClipApp {
        sent: bool,
        draft: TextEdit,
    }

    fn top_clip_view(s: &TopClipApp, _: &mut Cx<TopClipApp>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        // Header occupies `y = 0..100`; `timeline` (`y = 100..260`) is scrolled down 100 pt so
        // `u-0`'s resting destination (`y = 0..40` on screen) sits completely above `timeline`'s
        // 100 pt top clip seam. After rising clear of `composer-dock/prompt` (`y = 272..312`), the
        // still-airborne bubble crosses above `y = 100` (`VisibleRect::ClippedOut`).
        let header = el().key("header").size(400.0, 100.0).fill(Color::BLACK);
        let timeline = col()
            .key("timeline")
            .size(400.0, 160.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children(s.sent.then(|| {
                el().key("u-0")
                    .size(240.0, 40.0)
                    .child(text("scrolled target").font(style).color(Color::WHITE))
            }))
            .child(el().key("spacer").size(400.0, 400.0));
        let dock = col().key("composer-dock").size(400.0, 100.0).pt(12.0).child(
            text_input(&s.draft, style)
                .key("prompt")
                .label("Prompt")
                .size(320.0, 40.0)
                .placeholder("Add follow-up", Color::WHITE)
                .on_edit(|s: &mut TopClipApp| &mut s.draft),
        );
        col().key("root").size(400.0, 360.0).child(header).child(timeline).child(dock)
    }

    let mut rt = Runtime::new(
        TopClipApp { sent: false, draft: TextEdit::new("scrolled target") },
        top_clip_view,
        (400.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_to_y("timeline", 100.0);
    });
    rt.frame(0.0);

    rt.update(|s, tx| {
        s.sent = true;
        s.draft = TextEdit::default();
        tx.motion(rune_motion::Spring::new(0.45, 0.0));
        tx.launch("composer-dock/prompt", "timeline/u-0");
    });

    let mut prev_alpha = 0.0_f32;
    let mut saw_fading_before_clip_out = false;
    let mut saw_airborne_clipped_out_while_fading = false;

    for f in 0..180 {
        let anim = rt.frame(1.0 / 120.0);
        let prompt_id = node(&rt, "composer-dock/prompt");
        let bubble_id = node(&rt, "timeline/u-0");
        let alpha = rt.motion.launches().placeholder_alpha(prompt_id, rt.t, false);
        assert!(
            alpha >= prev_alpha - 1e-5,
            "frame {f}: placeholder alpha snapped backward from {prev_alpha} to {alpha}"
        );
        let vis = rt.core().visible_node_rect(bubble_id);
        if matches!(vis, VisibleRect::Rect(_)) && alpha > 0.0 && alpha < 1.0 {
            saw_fading_before_clip_out = true;
        }
        if rt.motion.launches().flying(bubble_id) && vis == VisibleRect::ClippedOut && alpha > 0.0 {
            saw_airborne_clipped_out_while_fading = true;
        }
        prev_alpha = alpha;
        if !anim {
            break;
        }
    }

    let prompt_id = node(&rt, "composer-dock/prompt");
    assert!(saw_fading_before_clip_out, "placeholder must begin fading while bubble is still visible");
    assert!(
        saw_airborne_clipped_out_while_fading,
        "airborne bubble must clip out above timeline's top seam while placeholder continues fading"
    );
    assert_eq!(rt.motion.launches().placeholder_alpha(prompt_id, rt.t, false), 1.0);
    assert!(glyphs_in(&rt, prompt_id) > 0);
    assert!(!rt.motion.launches().holds_placeholder());
    assert!(!rt.frame(1.0 / 120.0));
}

#[test]
fn unfocused_receiving_editor_inside_el_cache_fades_placeholder_cleanly_to_one() {
    struct CachedDockApp {
        sent: bool,
        draft: TextEdit,
    }

    fn cached_dock_view(s: &CachedDockApp, _: &mut Cx<CachedDockApp>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        let timeline = col().key("timeline").size(400.0, 240.0).children(
            s.sent.then(|| {
                // Distinct black ink on the departing bubble so `max_glyph_alpha_in` (filtering
                // white placeholder glyphs `q.fill[0] > 0.0`) tracks only the placeholder itself.
                el().key("u-0")
                    .size(220.0, 40.0)
                    .child(text("from cached dock").font(style).color(Color::BLACK))
            }),
        );
        // Stationary `.cache()` dock containing an unfocused `text_input`.
        let dock = col()
            .key("composer-dock")
            .cache()
            .size(400.0, 100.0)
            .pt(12.0)
            .fill(Color::BLACK)
            .child(
                text_input(&s.draft, style)
                    .key("prompt")
                    .label("Prompt")
                    .size(320.0, 40.0)
                    .placeholder("Cached placeholder", Color::WHITE)
                    .on_edit(|s: &mut CachedDockApp| &mut s.draft),
            );
        col().key("root").size(400.0, 340.0).child(timeline).child(dock)
    }

    let mut rt = Runtime::new(
        CachedDockApp { sent: false, draft: TextEdit::new("from cached dock") },
        cached_dock_view,
        (400.0, 340.0),
        Env::new(true, 1.0),
    );
    let mark_resident = |rt: &mut Runtime<CachedDockApp>| {
        let dock_id = node(rt, "composer-dock");
        if let Some(entry) = rt.core().paint.node_caches.or_init().get(&dock_id) {
            let sig = entry.signature;
            rt.core_mut().text.atlas.resident_caches.insert(dock_id.0, sig);
        }
    };
    rt.frame(0.0);
    mark_resident(&mut rt);
    rt.frame(0.0);
    mark_resident(&mut rt);

    rt.update(|s, tx| {
        s.sent = true;
        s.draft = TextEdit::default();
        tx.launch("composer-dock/prompt", "timeline/u-0");
    });

    let mut saw_live_mid_fade = false;
    let mut prev_glyph_alpha = 0.0_f32;
    let mut last_rasterized_glyph_alpha = 0.0_f32;

    for f in 0..180 {
        let anim = rt.frame(1.0 / 120.0);
        mark_resident(&mut rt);
        let dock_id = node(&rt, "composer-dock");
        let dock_idx = rt.tree.slot_of_id(dock_id).unwrap();
        let prompt_id = node(&rt, "composer-dock/prompt");
        let prompt_idx = rt.tree.slot_of_id(prompt_id).unwrap();
        assert!(
            !rt.tree.node(prompt_idx).input.as_ref().unwrap().edit.focused,
            "receiving editor must remain unfocused throughout the test"
        );
        let ga = max_white_glyph_alpha_in(&rt, prompt_id);
        if ga > 0.0 {
            last_rasterized_glyph_alpha = ga;
        }
        let alpha = rt.motion.launches().placeholder_alpha(prompt_id, rt.t, false);
        if alpha < 1.0 {
            assert!(
                rt.core().paint.cache_live_scratch[dock_idx],
                "frame {f}: El::cache() dock must stay live while unfocused placeholder alpha is {alpha}"
            );
            assert!(
                ga >= prev_glyph_alpha - 1e-4,
                "frame {f}: live placeholder glyph alpha regressed ({prev_glyph_alpha} -> {ga})"
            );
            prev_glyph_alpha = ga;
            if alpha > 0.1 && alpha < 0.9 {
                assert!(ga > 0.05, "mid-fade glyphs must draw live, not elide");
                saw_live_mid_fade = true;
            }
        }
        if !anim {
            break;
        }
    }

    let dock_id = node(&rt, "composer-dock");
    let dock_idx = rt.tree.slot_of_id(dock_id).unwrap();
    assert!(saw_live_mid_fade, "unfocused cached editor must paint live mid-fade frames");
    assert!(!rt.core().paint.cache_live_scratch[dock_idx], "dock returns to cacheable at alpha == 1.0");
    assert!(
        matches!(rt.core().paint.node_caches.or_init().get(&dock_id).map(|e| e.phase), Some(RasterPhase::Raster { .. })),
        "settled El::cache() dock records a full-alpha cached raster"
    );
    assert!(
        (last_rasterized_glyph_alpha - 1.0).abs() < 1e-3,
        "cached raster recorded placeholder at full alpha 1.0 (got {last_rasterized_glyph_alpha})"
    );
    assert!(!rt.motion.launches().holds_placeholder());
    assert!(!rt.frame(1.0 / 120.0), "settled cached dock rests at 0 Hz");
}