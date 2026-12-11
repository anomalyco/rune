//! Public-API integration tests for `CopyButton::{new, lazy, lazy_any, deferred, on_press_tx}`.

use rune::{Cx, El, Env, LiveRegion, Runtime, Tx, col};
use rune_kit::{CopyButton, CopyButtonState, Kit};

#[test]
fn copy_button_eager_lazy_and_deferred_async_flows() {
    struct App {
        eager: CopyButtonState,
        lazy: CopyButtonState,
        deferred: CopyButtonState,
        guard: bool,
        lazy_calls: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .items_start()
            .child(
                CopyButton::new("eager-value")
                    .show_label(true)
                    .label("Copy eager")
                    .copied_label("Eager copied")
                    .duration(1.0)
                    .bind(&s.eager, |a: &mut App| &mut a.eager)
                    .build(&k)
                    .key("eager"),
            )
            .child(
                CopyButton::lazy(|a: &mut App| {
                    a.lazy_calls += 1;
                    a.guard.then(|| format!("lazy-{}", a.lazy_calls))
                })
                .duration(1.0)
                .bind(&s.lazy, |a: &mut App| &mut a.lazy)
                .build(&k)
                .key("lazy"),
            )
            .child(
                CopyButton::deferred()
                    .copied(s.deferred.is_copied())
                    .copied_label("Async done")
                    .on_copy(|a: &mut App, tx| {
                        if !a.guard {
                            return;
                        }
                        tx.copy_then("deferred-value", |a: &mut App, res, tx| {
                            if res.is_ok() {
                                a.deferred.trigger_tx(1.0, tx);
                                tx.announce("Async done", LiveRegion::Polite);
                            }
                        });
                    })
                    .build(&k)
                    .key("deferred"),
            )
    }

    fn poll(s: &mut App, now: f64, _: &mut Tx) -> bool {
        let a = s.eager.poll(now);
        let b = s.lazy.poll(now);
        let c = s.deferred.poll(now);
        a || b || c
    }

    let mut rt = Runtime::new(
        App {
            eager: CopyButtonState::new(),
            lazy: CopyButtonState::new(),
            deferred: CopyButtonState::new(),
            guard: false,
            lazy_calls: 0,
        },
        view,
        (320.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(poll);
    rt.frame(0.0);

    // 1. Eager parity: copies immediately and enters confirmation state.
    assert_eq!(rt.state.lazy_calls, 0);
    rt.click("eager");
    rt.frame(0.0);
    let eager_write = rt.take_copy_request().expect("eager copy request");
    assert_eq!(eager_write.content().text(), "eager-value");
    assert!(rt.state.eager.is_copied());

    // 2. Lazy returning None skips clipboard write and confirmation.
    rt.click("lazy");
    rt.frame(0.0);
    assert_eq!(rt.state.lazy_calls, 1);
    assert!(rt.take_copy_request().is_none());
    assert!(!rt.state.lazy.is_copied());

    // 3. Lazy returning Some computes on press, copies, and enters confirmation.
    rt.update(|s, _| s.guard = true);
    rt.click("lazy");
    rt.frame(0.0);
    assert_eq!(rt.state.lazy_calls, 2);
    let lazy_write = rt.take_copy_request().expect("lazy copy request");
    assert_eq!(lazy_write.content().text(), "lazy-2");
    assert!(rt.state.lazy.is_copied());

    // 4. Deferred async flow confirms only after host completes copy_then with Ok(()).
    rt.click("deferred");
    rt.frame(0.0);
    let deferred_write = rt.take_copy_request().expect("deferred copy request");
    assert_eq!(deferred_write.content().text(), "deferred-value");
    let id = deferred_write.id().expect("deferred completion id");
    assert!(!rt.state.deferred.is_copied());

    assert!(rt.complete_copy(id, Ok(())));
    rt.frame(0.0);
    assert!(rt.state.deferred.is_copied());

    // 5. All confirmation windows expire cleanly on app clock.
    rt.frame(1.2);
    assert!(!rt.state.eager.is_copied());
    assert!(!rt.state.lazy.is_copied());
    assert!(!rt.state.deferred.is_copied());
}
