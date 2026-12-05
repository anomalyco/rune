use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::share::{Effect, Event, Pending, State, step};
use crate::{Cx, El, Env, PopupAnchor, Runtime, Share, ShareError, ShareResult, Tx, el};

#[derive(Default)]
struct App {
    share: Share,
    heard: Vec<ShareResult>,
}

fn view(_: &App, _: &mut Cx<App>) -> El {
    el().key("share").size(80.0, 20.0).on_press_tx(|s: &mut App, tx: &mut Tx| {
        tx.share(s.share.clone(), "share", |s: &mut App, result, _| s.heard.push(result));
    })
}

fn app(share: Share) -> Runtime<App> {
    let mut rt = Runtime::new(App { share, ..Default::default() }, view, (200.0, 100.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt
}

fn press(rt: &mut Runtime<App>) {
    rt.pointer_down(10.0, 10.0);
    rt.pointer_up(10.0, 10.0);
    rt.frame(1.0 / 60.0);
}

fn link() -> Share {
    Share::new().title("Notes").url("https://example.com/notes/42")
}

#[test]
fn share_builder_is_empty_and_error_display() {
    assert!(Share::new().is_empty());
    assert!(Share::new().title("Only title").is_empty());
    assert!(Share::new().text("").url("").is_empty());
    assert!(!Share::new().text("hello").is_empty());
    assert!(!Share::new().url("https://example.com/").is_empty());
    assert!(!Share::new().file("notes.pdf").is_empty());

    assert_eq!(ShareError::Empty.to_string(), "nothing to share");
    assert_eq!(ShareError::Busy.to_string(), "a share sheet is already open");
    assert_eq!(ShareError::Unsupported("nope".into()).to_string(), "sharing is unsupported: nope");
    assert_eq!(ShareError::Failed("boom".into()).to_string(), "couldn't share: boom");
}

#[test]
fn state_machine_ignores_stale_or_unexpected_events() {
    let p = |id| Pending { id, share: link(), anchor: PopupAnchor::Point(4.0, 8.0) };
    let mut state = State::Idle;
    assert!(step(&mut state, Event::Shown).is_empty());
    assert!(step(&mut state, Event::Answered(1, Ok(None))).is_empty());
    assert!(step(&mut state, Event::Refused("no".into())).is_empty());
    assert_eq!(state, State::Idle);

    assert!(step(&mut state, Event::Asked(p(1))).is_empty());
    assert_eq!(state, State::Requested(p(1)));
    assert!(step(&mut state, Event::Answered(1, Ok(None))).is_empty(), "not shown yet");
    assert_eq!(state, State::Requested(p(1)));

    assert!(step(&mut state, Event::Shown).is_empty());
    assert_eq!(state, State::Showing(p(1)));
    assert!(step(&mut state, Event::Answered(99, Ok(None))).is_empty(), "stale id ignored");
    assert_eq!(state, State::Showing(p(1)));

    let effects: Vec<_> = step(&mut state, Event::Answered(1, Ok(Some("Mail".into())))).into_iter().collect();
    assert_eq!(effects, [Effect::Answer(1, Ok(Some("Mail".into())))]);
    assert_eq!(state, State::Idle);
}

#[test]
fn a_share_waits_open_until_answered_and_its_callback_runs_on_a_later_frame() {
    let mut rt = app(link());
    press(&mut rt);
    assert_eq!(rt.share_json().unwrap()["url"], "https://example.com/notes/42");
    assert_eq!(rt.share_json().unwrap()["title"], "Notes");
    rt.frame(2.0 / 60.0);
    assert!(rt.state.heard.is_empty(), "it stays open across frames");

    rt.resolve_share(Ok(Some("com.apple.UIKit.activity.Mail".into()))).unwrap();
    assert!(rt.share_json().is_none());
    assert!(rt.keys_queued(), "hidden window still delivers queued share answer");
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.heard, [Ok(Some("com.apple.UIKit.activity.Mail".into()))]);
    assert!(rt.resolve_share(Ok(None)).is_err(), "nothing is open");
}

#[test]
fn a_second_share_while_one_is_open_is_busy_and_an_empty_one_is_refused() {
    let mut rt = app(link());
    press(&mut rt);
    press(&mut rt);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.heard, [Err(ShareError::Busy)]);
    rt.resolve_share(Ok(None)).unwrap();
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.heard[1], Ok(None), "the first is still answered");

    let mut rt = app(Share::new().text(""));
    press(&mut rt);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.heard, [Err(ShareError::Empty)]);
    assert!(rt.share_json().is_none());
}

#[test]
fn a_host_shows_it_by_its_anchor_in_window_points_and_answers_later() {
    let mut rt = app(link().file("notes.pdf"));
    press(&mut rt);
    let woken = Arc::new(AtomicUsize::new(0));
    let counter = woken.clone();
    let shown = rt
        .core_mut()
        .take_share(Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        }))
        .expect("the host takes it");
    assert_eq!(shown.share.files, [PathBuf::from("notes.pdf")]);
    let [x, y, w, h] = shown.anchor.expect("the keyed element anchors it");
    assert!(x >= 0.0 && y >= 0.0 && w > 0.0 && h > 0.0);
    assert!(rt.core_mut().take_share(Arc::new(|| {})).is_none(), "showing, so not taken again");

    rt.frame(2.0 / 60.0);
    assert!(rt.state.heard.is_empty());
    shown.reply.send(Ok(None));
    assert_eq!(woken.load(Ordering::Relaxed), 1);
    assert!(rt.keys_queued(), "un-drained host reply counts in keys_queued");
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.heard, [Ok(None)]);
}

#[test]
fn point_anchor_and_missing_key_anchor_resolve_cleanly() {
    let mut rt = app(link());
    rt.update(|_, tx| {
        tx.share(link(), (12.0, 24.0), |s: &mut App, result, _| s.heard.push(result));
    });
    let shown = rt.core_mut().take_share(Arc::new(|| {})).expect("point-anchored share");
    assert_eq!(shown.anchor, Some([12.0, 24.0, 0.0, 0.0]));
    shown.reply.send(Ok(None));
    rt.frame(1.0 / 60.0);

    rt.update(|_, tx| {
        tx.share(link(), "missing-key", |s: &mut App, result, _| s.heard.push(result));
    });
    let shown = rt.core_mut().take_share(Arc::new(|| {})).expect("missing-key share");
    assert_eq!(shown.anchor, None);
    shown.reply.send(Ok(None));
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.heard, [Ok(None), Ok(None)]);
}

#[test]
fn a_host_without_a_share_sheet_refuses_it() {
    let mut rt = app(link());
    press(&mut rt);
    rt.core_mut().refuse_share("no share sheet here");
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.heard, [Err(ShareError::Unsupported("no share sheet here".into()))]);
}

#[test]
fn an_overlay_refuses_shares_immediately() {
    let mut rt = app(link());
    rt.core_mut().host.native_overlay = true;
    press(&mut rt);
    assert!(rt.share_json().is_none(), "overlays never leave a share pending");
    assert!(rt.keys_queued(), "refusal is queued for delivery");
    rt.frame(2.0 / 60.0);
    assert!(matches!(rt.state.heard.as_slice(), [Err(ShareError::Unsupported(_))]));
}

#[test]
fn embed_frame_keeps_share_only_when_host_opts_in() {
    let mut rt_default = app(link());
    press(&mut rt_default);
    {
        let (core, mut app) = rt_default.split_mut();
        crate::platform::embed_frame::flush_requests_with(core, &mut app, false);
    }
    assert!(rt_default.share_json().is_none(), "default embedded host refuses shares");
    rt_default.frame(2.0 / 60.0);
    assert!(matches!(rt_default.state.heard.as_slice(), [Err(ShareError::Unsupported(_))]));

    let mut rt_host = app(link());
    rt_host.core_mut().host.share_sheets = true;
    press(&mut rt_host);
    {
        let (core, mut app) = rt_host.split_mut();
        crate::platform::embed_frame::flush_requests_with(core, &mut app, false);
    }
    assert!(rt_host.share_json().is_some(), "host with share_sheets keeps share pending");
    rt_host.resolve_share(Ok(Some("AirDrop".into()))).unwrap();
    rt_host.frame(2.0 / 60.0);
    assert_eq!(rt_host.state.heard, [Ok(Some("AirDrop".into()))]);
}

#[test]
fn a_window_going_away_answers_its_waiting_or_shown_share_once_while_its_state_lives() {
    let mut rt = app(link());
    press(&mut rt);
    rt.cancel_shares();
    assert_eq!(rt.state.heard, [Ok(None)], "a share the host never took answers at once");
    assert!(rt.share_json().is_none());

    press(&mut rt);
    let shown = rt.core_mut().take_share(Arc::new(|| {})).expect("the host takes it");
    rt.cancel_shares();
    assert_eq!(rt.state.heard, [Ok(None), Ok(None)], "a shown share answers too");
    shown.reply.send(Ok(Some("com.apple.share.Mail".into())));
    rt.frame(2.0 / 60.0);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.heard.len(), 2, "the picker's late answer is ignored");

    rt.update(|_, tx| {
        tx.share(link(), "share", |s: &mut App, result, tx| {
            s.heard.push(result);
            tx.share(link(), "share", |s: &mut App, follow, _| s.heard.push(follow));
        });
    });
    rt.cancel_shares();
    assert_eq!(
        rt.state.heard[2..],
        [Ok(None), Ok(None)],
        "a share its callback asks for is answered as well"
    );
    assert!(rt.share_json().is_none());
}

#[test]
fn cancel_shares_bounds_re_requesting_callbacks() {
    fn re_share(s: &mut App, result: ShareResult, tx: &mut Tx) {
        s.heard.push(result);
        tx.share(link(), "share", re_share);
    }
    let mut rt = app(link());
    rt.update(|_, tx| {
        tx.share(link(), "share", re_share);
    });
    rt.cancel_shares();
    assert_eq!(rt.state.heard.len(), 64);
    assert!(rt.share_json().is_none());
}

#[test]
fn tx_and_el_sizes_stay_within_budget() {
    assert_eq!(std::mem::size_of::<El>(), 192);
    assert!(std::mem::size_of::<Tx>() <= 400);
}
