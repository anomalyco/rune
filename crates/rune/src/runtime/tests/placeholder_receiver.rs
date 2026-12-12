use super::*;
use crate::render::KIND_GLYPH;
use crate::{Color, Cx, El, Env, Ime, ScrollSpec, TextEdit, TextStyle, col, el, text, text_input};

/// A draft editor whose card is matched to the docked card it becomes, plus an unrelated card
/// with an editor of its own (the same leaf key) to catch a guard that leaks across the window.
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
            other: TextEdit::new("other body"),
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
        let mut docked = col().key("docked-card").matched("card").w_full().h(120.0);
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
        .nodes
        .iter()
        .find(|n| n.path.as_str().ends_with(suffix))
        .unwrap_or_else(|| panic!("{suffix} not in tree"))
        .id
}

/// Glyphs painted inside `node`'s drawn rect, in this window's instances.
fn glyphs_in<S>(rt: &Runtime<S>, node: NodeId) -> usize {
    let i = rt.tree.node_index[&node];
    let r = rt.paint.drawn[i];
    let s = rt.env.scale;
    let [x0, y0, x1, y1] = [r[0] * s, r[1] * s, (r[0] + r[2]) * s, (r[1] + r[3]) * s];
    rt.instances
        .iter()
        .filter(|q| {
            q.params[1] == KIND_GLYPH
                && q.rect[0] + q.rect[2] > x0
                && q.rect[0] < x1
                && q.rect[1] + q.rect[3] > y0
                && q.rect[1] < y1
        })
        .count()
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
    assert!(!rt.tree.node_index.contains_key(&source), "the draft editor left with its card");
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
}

#[test]
fn an_unpaired_editor_with_the_same_leaf_key_is_never_hidden() {
    let mut rt = runtime();
    let source = node(&rt, "draft-card/editor");
    rt.update(|s, tx| {
        s.sent = true;
        s.docked_has_editor = false;
        tx.launch("draft-card/editor", "docked-card/bubble");
    });
    rt.frame(1.0 / 60.0);
    let other = node(&rt, "other-card/editor");
    assert!(!rt.tree.node_index.contains_key(&source));
    let launches = rt.motion.launches();
    assert_eq!(launches.placeholder_bound_to(other), None, "a bare leaf key elsewhere never receives the guard");
    assert_eq!(launches.placeholder_alpha(other, rt.t, false), 1.0);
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
    let path = rt.tree.nodes[rt.tree.node_index[&receiver]].path.to_string();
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
        docked_has_prompt: bool,
        draft: TextEdit,
        docked: TextEdit,
        sibling: TextEdit,
    }

    fn composer_card(
        s_edit: &TextEdit,
        is_dest: bool,
        has_prompt: bool,
        edit_fn: fn(&mut NestedApp) -> &mut TextEdit,
    ) -> El {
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
        col().key("composer").matched("composer").w_full().h(96.0).child(editor)
    }

    fn nested_view(s: &NestedApp, _: &mut Cx<NestedApp>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        let main = if !s.sent {
            col().key("draft-page").w_full().child(composer_card(
                &s.draft,
                false,
                true,
                |s| &mut s.draft,
            ))
        } else {
            col()
                .key("session-page")
                .w_full()
                .child(
                    el().key("bubble")
                        .size(200.0, 40.0)
                        .child(text("hello").font(style).color(Color::WHITE)),
                )
                .child(composer_card(&s.docked, true, s.docked_has_prompt, |s| &mut s.docked))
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

    let make = |docked_has_prompt| {
        let mut rt = Runtime::new(
            NestedApp {
                sent: false,
                docked_has_prompt,
                draft: TextEdit::new("hello"),
                docked: TextEdit::default(),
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
    let mut rt = make(true);
    rt.update(|s, tx| {
        s.sent = true;
        tx.launch("composer/editor/editor-scroll/editor-pad/prompt-clip/prompt", "session-page/bubble");
    });
    rt.frame(1.0 / 60.0);
    let docked_prompt = node(&rt, "session-page/composer/editor/editor-scroll/#0/editor-pad/prompt-clip/prompt");
    let sibling_prompt = node(&rt, "shell/#1/editor/editor-scroll/#0/editor-pad/prompt-clip/prompt");
    assert_eq!(rt.motion.launches().placeholder_alpha(docked_prompt, rt.t, false), 0.0);
    assert_eq!(rt.motion.launches().placeholder_alpha(sibling_prompt, rt.t, false), 1.0);

    // 2. When the paired docked card omits its prompt (e.g. a permission dock), the lookup stops
    //    at the paired card and never climbs out to `shell` to hide the sibling card's prompt.
    let mut rt = make(false);
    rt.update(|s, tx| {
        s.sent = true;
        tx.launch("composer/editor/editor-scroll/editor-pad/prompt-clip/prompt", "session-page/bubble");
    });
    rt.frame(1.0 / 60.0);
    let sibling_prompt = node(&rt, "shell/#1/editor/editor-scroll/#0/editor-pad/prompt-clip/prompt");
    assert_eq!(rt.motion.launches().placeholder_bound_to(sibling_prompt), None);
    assert_eq!(rt.motion.launches().placeholder_alpha(sibling_prompt, rt.t, false), 1.0);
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
        let bubble = rt.core().visible_node_rect(bubble_id).expect("bubble visible");
        let editor = rt.core().visible_node_rect(prompt_id).expect("editor visible");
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