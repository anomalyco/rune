//! The "Lists/Live tail growth" playground story: an unprompted timer `poll` mounts a compact
//! feathered fold row ("Ran 1 command", with its digit inside a 1.5 pt linear-masked odometer
//! wheel) into a `virtual_rows` growth stack above a steady "Thinking…" status trace.

use std::time::Duration;

use rune::tok::{self, radius};
use rune::{
    Cx, El, GrowthSpec, ScrollSpec, Spring, Story, TextStyle, Transition, Tx, col, el, row, text,
};

#[derive(Default)]
enum AutoMount {
    #[default]
    Unscheduled,
    Waiting(f64),
    Done,
}

#[derive(Default)]
pub(crate) struct LiveTailDemo {
    pub(crate) commands: usize,
    auto: AutoMount,
}

pub(crate) fn story() -> Story<LiveTailDemo> {
    Story::new("Lists/Live tail growth", LiveTailDemo::default, view)
        .poll(poll)
        .trigger('r', "Replay timer mount", |_, _| {})
        .trigger('a', "Mount another command row", |s, play| {
            s.commands = (s.commands + 1).min(4);
            s.auto = AutoMount::Done;
            play.grow_visible_tail("timeline");
        })
        .variant("Auto mount", |_| {})
        .variant("Settled", |s| {
            s.commands = 1;
            s.auto = AutoMount::Done;
        })
}

fn poll(s: &mut LiveTailDemo, _clock: f64, tx: &mut Tx) -> bool {
    let now = tx.t();
    match s.auto {
        AutoMount::Done => false,
        AutoMount::Unscheduled => {
            s.auto = AutoMount::Waiting(now + 0.30);
            tx.wake_after(Duration::from_millis(300));
            false
        }
        AutoMount::Waiting(due) if now < due => {
            tx.wake_after(Duration::from_secs_f64(due - now));
            false
        }
        AutoMount::Waiting(_) => {
            s.commands = 1;
            s.auto = AutoMount::Done;
            tx.grow_visible_tail("timeline");
            true
        }
    }
}

fn row_count(s: &LiveTailDemo) -> usize {
    3 + s.commands
}

fn row_key(s: &LiveTailDemo, i: usize) -> String {
    match i {
        0 => "prompt".to_owned(),
        1 => "thought".to_owned(),
        n if n < 2 + s.commands => format!("cmd-{}", n - 1),
        _ => "thinking".to_owned(),
    }
}

pub(crate) fn view(s: &LiveTailDemo, cx: &mut Cx<LiveTailDemo>) -> El {
    let dark = cx.system_dark();
    let t = tok::theme(dark);
    let accent = tok::accent(0, dark);
    let muted = t.text_secondary;
    let body_font = TextStyle::new(13.5, 450.0);
    let trace_font = TextStyle::new(13.0, 500.0);

    let timeline = col()
        .key("timeline")
        .w_full()
        .px(18.0)
        .py(14.0)
        .growth(GrowthSpec::default())
        .virtual_rows(
            row_count(s),
            32.0,
            |s: &LiveTailDemo, i| row_key(s, i).into(),
            move |s: &LiveTailDemo, i| match i {
                0 => col()
                    .w_full()
                    .pb(12.0)
                    .child(
                        col()
                            .w_full()
                            .px(12.0)
                            .py(9.0)
                            .radius(radius::MD)
                            .fill(t.control_track)
                            .child(
                                text("Run the targeted soft-edge suite and verify the live tail.")
                                    .font(body_font)
                                    .color(t.text)
                                    .w_full()
                                    .wrap(),
                            ),
                    ),
                1 => col()
                    .w_full()
                    .pb(10.0)
                    .gap(6.0)
                    .child(text("Thought for 4s").font(trace_font).color(muted))
                    .child(
                        text("Checking inherited fade origins across nested odometer wheels before executing the test command.")
                            .font(body_font)
                            .color(t.text)
                            .w_full()
                            .wrap(),
                    ),
                n if n < 2 + s.commands => {
                    let count = n - 1;
                    let noun = if count == 1 { "command" } else { "commands" };
                    let digit_wheel = row()
                        .key("digit-wheel")
                        .h(19.0)
                        .center_y()
                        .clip_fade_linear(0.0, 1.5, 0.0, 1.5)
                        .child(text(count.to_string()).font(trace_font).color(muted));
                    row()
                        .w_full()
                        .h(31.0)
                        .pt(4.0)
                        .pb(8.0)
                        .gap(4.0)
                        .center_y()
                        .fold_glide(Spring::new(0.26, 0.0))
                        .fold_feather(10.0)
                        .transition(Transition::asymmetric(
                            Transition::opacity(),
                            Transition::identity(),
                        ))
                        .child(el().size(6.0, 6.0).radius(3.0).fill(accent))
                        .child(text("Ran").font(trace_font).color(muted))
                        .child(digit_wheel)
                        .child(text(noun).font(trace_font).color(muted))
                }
                _ => row()
                    .w_full()
                    .h(28.0)
                    .pt(2.0)
                    .gap(6.0)
                    .center_y()
                    .child(el().size(6.0, 6.0).radius(3.0).fill(muted).opacity(0.6))
                    .child(text("Thinking…").font(trace_font).color(muted)),
            },
        );

    col().w_full().h_full().center().padding(16.0).child(
        col()
            .key("live-tail-card")
            .w(460.0)
            .h(260.0)
            .radius(radius::LG)
            .fill(t.card)
            .outline(1.0, 0.0, t.card_border)
            .child(
                col()
                    .key("live-tail-scroll")
                    .w_full()
                    .h_full()
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(timeline),
            ),
    )
}