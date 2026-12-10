//! Public-API tests for custom/headless clipboard write completion
//! (`Runtime::take_copy_request`, `ClipboardWrite::id`, and `Runtime::complete_copy`).

use std::sync::Arc;
use std::time::Duration;

use rune::{
    ClipboardContent, ClipboardOffer, CopyError, CopyImageError, Cx, El, Env, ImageCache,
    Runtime, el,
};

#[derive(Default)]
struct State {
    results: Vec<Result<(), CopyError>>,
    tagged: Vec<(&'static str, Result<(), CopyError>)>,
    image_results: Vec<Result<(), CopyImageError>>,
}

fn view(_: &State, _: &mut Cx<State>) -> El {
    el()
}

fn runtime() -> Runtime<State> {
    let mut rt = Runtime::new(State::default(), view, (120.0, 80.0), Env::default());
    rt.frame(0.0);
    rt
}

#[test]
fn copy_then_take_and_complete_ok_fires_callback_once() {
    let mut rt = runtime();
    assert!(rt.take_copy_request().is_none());

    rt.update(|_, tx| {
        tx.copy_then("hello host", |s: &mut State, res, _| s.results.push(res));
    });

    let write = rt.take_copy_request().expect("pending copy write");
    assert_eq!(&*write, "hello host");
    assert_eq!(write.content().text(), "hello host");
    assert!(!write.is_secret());
    let id = write.id().expect("copy_then write must expose completion id");
    assert!(id > 0);
    assert!(rt.take_copy_request().is_none(), "second take must return None");

    // Advancing a frame before completion leaves the callback unsettled.
    rt.frame(0.0);
    assert!(rt.state.results.is_empty());

    // First completion queues the callback; duplicate completion before frame is a no-op.
    assert!(rt.complete_copy(id, Ok(())));
    assert!(rt.has_pending_input());
    assert!(!rt.complete_copy(id, Err(CopyError::Failed("duplicate".into()))));

    rt.frame(0.0);
    assert_eq!(rt.state.results, vec![Ok(())]);

    // Duplicate completion after frame is also a safe no-op and does not wake a frame.
    assert!(!rt.complete_copy(id, Ok(())));
    assert!(!rt.has_pending_input());
}

#[test]
fn copy_then_complete_err_and_superseded_fire_callback_cleanly() {
    let mut rt = runtime();

    rt.update(|_, tx| {
        tx.copy_then("osc52 fail", |s: &mut State, res, _| s.results.push(res));
    });
    let write = rt.take_copy_request().expect("pending copy write");
    let id = write.id().expect("completion id");
    assert!(rt.complete_copy(id, Err(CopyError::Failed("OSC 52 unavailable".into()))));
    rt.frame(0.0);
    assert_eq!(
        rt.state.results,
        vec![Err(CopyError::Failed("OSC 52 unavailable".into()))],
    );

    rt.update(|_, tx| {
        tx.copy_then("host superseded", |s: &mut State, res, _| s.results.push(res));
    });
    let write2 = rt.take_copy_request().expect("second pending copy write");
    let id2 = write2.id().expect("second completion id");
    assert!(id2 > id);
    assert!(rt.complete_copy(id2, Err(CopyError::Superseded)));
    rt.frame(0.0);
    assert_eq!(
        rt.state.results,
        vec![
            Err(CopyError::Failed("OSC 52 unavailable".into())),
            Err(CopyError::Superseded),
        ],
    );
}

#[test]
fn unknown_and_untaken_completion_ids_are_safe_noops() {
    let mut rt = runtime();

    assert!(!rt.complete_copy(0, Ok(())));
    assert!(!rt.complete_copy(999_999, Err(CopyError::Failed("missing".into()))));
    assert!(!rt.has_pending_input());

    // Queue a copy_then without draining it yet; guessing its id before take_copy_request() must
    // not settle the untaken write prematurely.
    rt.update(|_, tx| {
        tx.copy_then("not yet taken", |s: &mut State, res, _| s.results.push(res));
    });
    assert!(!rt.complete_copy(1, Ok(())));
    assert!(!rt.has_pending_input());

    let write = rt.take_copy_request().expect("untaken write still present");
    let id = write.id().expect("completion id");
    assert_eq!(id, 1);
    assert!(rt.complete_copy(id, Ok(())));
    rt.frame(0.0);
    assert_eq!(rt.state.results, vec![Ok(())]);
}

#[test]
fn plain_copy_variants_have_no_completion_id_and_settle_cleanly() {
    let mut rt = runtime();

    rt.update(|_, tx| tx.copy("plain text"));
    let plain = rt.take_copy_request().expect("plain copy");
    assert_eq!(&*plain, "plain text");
    assert_eq!(plain.id(), None);

    rt.update(|_, tx| {
        tx.copy_rich(ClipboardContent::new("rich").with_html("<b>rich</b>"));
    });
    let rich = rt.take_copy_request().expect("rich copy");
    assert_eq!(rich.content().text(), "rich");
    assert_eq!(rich.content().html(), Some("<b>rich</b>"));
    assert_eq!(rich.id(), None);

    rt.update(|_, tx| {
        let _secret = tx.copy_secret("hunter2", Duration::from_secs(5));
    });
    let secret = rt.take_copy_request().expect("secret copy");
    assert!(secret.is_secret());
    assert_eq!(secret.content().text(), "hunter2");
    assert_eq!(secret.id(), None);

    rt.update(|_, tx| {
        tx.copy_formats(ClipboardOffer::new().text("offer"));
    });
    let offer = rt.take_copy_request().expect("offer copy");
    assert_eq!(offer.content().text(), "offer");
    assert_eq!(offer.id(), None);

    rt.frame(0.0);
    assert!(rt.state.results.is_empty());
    assert!(!rt.has_pending_input());
}

#[test]
fn erased_rich_formats_image_and_pipelined_writes_complete_accurately() {
    let mut rt = runtime();

    // Erased, rich, formats, and image callbacks all settle through complete_copy.
    rt.update(|_, tx| {
        tx.copy_then_erased("erased", |s, res, _| {
            s.downcast::<State>().tagged.push(("erased", res));
        });
    });
    let w_erased = rt.take_copy_request().expect("erased write");
    assert!(rt.complete_copy(w_erased.id().expect("erased id"), Ok(())));

    rt.update(|_, tx| {
        tx.copy_rich_then(
            ClipboardContent::new("rich").with_html("<i>rich</i>"),
            |s: &mut State, res, _| s.tagged.push(("rich", res)),
        );
    });
    let w_rich = rt.take_copy_request().expect("rich write");
    assert!(rt.complete_copy(
        w_rich.id().expect("rich id"),
        Err(CopyError::Failed("rich unsupported".into())),
    ));

    rt.update(|_, tx| {
        tx.copy_formats_then(
            ClipboardOffer::new()
                .mime("application/x-rune-test", b"ok".to_vec())
                .text("formats"),
            |s: &mut State, res, _| s.tagged.push(("formats", res)),
        );
    });
    let w_fmt = rt.take_copy_request().expect("formats write");
    assert!(rt.complete_copy(w_fmt.id().expect("formats id"), Ok(())));

    let images = ImageCache::new(Arc::new(|| {}));
    let img = images.rgba(1, 1, vec![10, 20, 30, 255]);
    rt.update(move |_, tx| {
        tx.copy_image_then(&img, |s: &mut State, res, _| s.image_results.push(res));
    });
    let w_img = rt.take_copy_request().expect("image write");
    assert!(rt.complete_copy(
        w_img.id().expect("image id"),
        Err(CopyError::Failed("images unsupported on TUI".into())),
    ));

    rt.frame(0.0);
    assert_eq!(
        rt.state.tagged,
        vec![
            ("erased", Ok(())),
            ("rich", Err(CopyError::Failed("rich unsupported".into()))),
            ("formats", Ok(())),
        ],
    );
    assert_eq!(
        rt.state.image_results,
        vec![Err(CopyImageError::Failed("images unsupported on TUI".into()))],
    );
}

#[test]
fn pipelined_async_writes_and_callback_chaining_preserve_ids() {
    let mut rt = runtime();

    // Two async writes taken before either settles can complete in any order.
    rt.update(|_, tx| {
        tx.copy_then("first", |s: &mut State, res, _| s.tagged.push(("first", res)));
    });
    let id1 = rt.take_copy_request().expect("first").id().expect("id1");

    rt.update(|_, tx| {
        tx.copy_then("second", |s: &mut State, res, _| s.tagged.push(("second", res)));
    });
    let id2 = rt.take_copy_request().expect("second").id().expect("id2");
    assert!(id2 > id1);

    assert!(rt.complete_copy(id2, Ok(())));
    assert!(rt.complete_copy(id1, Err(CopyError::Superseded)));
    rt.frame(0.0);
    assert_eq!(
        rt.state.tagged,
        vec![("second", Ok(())), ("first", Err(CopyError::Superseded))],
    );

    // A copy_then callback that queues a follow-up copy_then latches a fresh id.
    rt.update(|_, tx| {
        tx.copy_then("outer", |s: &mut State, res, tx| {
            s.tagged.push(("outer", res));
            tx.copy_then("inner", |s: &mut State, res2, _| {
                s.tagged.push(("inner", res2));
            });
        });
    });
    let outer_id = rt.take_copy_request().expect("outer").id().expect("outer id");
    assert!(rt.complete_copy(outer_id, Ok(())));
    rt.frame(0.0);

    let inner = rt.take_copy_request().expect("inner copy latched from callback");
    assert_eq!(&*inner, "inner");
    let inner_id = inner.id().expect("inner id");
    assert!(inner_id > outer_id);
    assert!(rt.complete_copy(inner_id, Ok(())));
    rt.frame(0.0);
    assert_eq!(
        rt.state.tagged,
        vec![
            ("second", Ok(())),
            ("first", Err(CopyError::Superseded)),
            ("outer", Ok(())),
            ("inner", Ok(())),
        ],
    );
}

#[test]
fn superseding_untaken_copy_then_auto_settles_first_and_keeps_second_completable() {
    let mut rt = runtime();

    rt.update(|_, tx| {
        tx.copy_then("first", |s: &mut State, res, _| s.tagged.push(("first", res)));
    });
    // Overwrite before the host drains `first`: `first` auto-settles with Superseded.
    rt.update(|_, tx| {
        tx.copy_then("second", |s: &mut State, res, _| s.tagged.push(("second", res)));
    });

    let write = rt.take_copy_request().expect("winning copy");
    assert_eq!(&*write, "second");
    let id = write.id().expect("second id");
    assert!(rt.complete_copy(id, Ok(())));
    rt.frame(0.0);

    assert_eq!(
        rt.state.tagged,
        vec![("first", Err(CopyError::Superseded)), ("second", Ok(()))],
    );
}
