//! Unit tests for static [`Key`] access, unscheduled callback unpinning, and [`HostCtx::async_fn`]
//! re-entrancy across [`Session`].

use std::cell::Cell;
use std::rc::Rc;

use rune::{Cx, Env, Runtime};

use super::{HostCtx, Key, Session, Val};
use crate::{Data, Script, ScriptOptions, Sources};

struct DropCounter(Rc<Cell<usize>>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

#[test]
fn static_key_and_host_ctx_key_roundtrip() {
    const STATIC_KEY: Key = Key::new("answer");
    assert_eq!(STATIC_KEY.as_str(), "answer");

    let mut session = Session::start(psychoscript::Limits::default())
        .map_err(crate::ScriptError::from)
        .expect("start session");
    session
        .with_ctx(|ctx| {
            let obj = ctx.new_object_with(&[(STATIC_KEY, Val::num(42.0))]);
            assert_eq!(ctx.obj_get_f64(obj, STATIC_KEY), Some(42.0));

            let ctx_ref: &HostCtx<'_> = ctx;
            let extra = ctx_ref.key("extra");
            assert_eq!(extra.as_str(), "extra");
            ctx.obj_set(obj, extra, Val::num(99.0));
            assert_eq!(ctx.obj_get_f64(obj, extra), Some(99.0));
        })
        .map_err(crate::ScriptError::from)
        .expect("with_ctx");
}

#[test]
fn host_bridge_without_sched_unpins_callbacks_and_async_fn_allows_reentry() {
    let mut session = Session::start(psychoscript::Limits::default()).expect("start");
    let dropped = Rc::new(Cell::new(0usize));
    session
        .with_ctx(|ctx| {
            let bridge = crate::task::build_host_bridge(ctx, Rc::new(|_, _| {}));
            for op in [0, 1, 2] {
                let guard = DropCounter(dropped.clone());
                let cb = ctx.new_local_fn("unscheduledCb", move |_, _| {
                    let _keep = &guard;
                    Ok(Val::UNDEFINED)
                });
                let id = if op == 0 {
                    ctx.call_fn_val(bridge, Val::UNDEFINED, &[Val::from(0), cb])
                } else {
                    ctx.call_fn_val(bridge, Val::UNDEFINED, &[Val::from(op), Val::num(0.5), cb])
                }
                .expect("bridge op");
                assert_eq!(id.as_f64(), Some(0.0));
            }
        })
        .expect("with_ctx");
    session.collect_garbage();
    assert_eq!(
        dropped.get(),
        3,
        "defer, delay, and wait must all unpin callbacks when Sched is absent"
    );

    // Re-entering JS from an async_fn start callback must not collide with a RefCell<Sched> borrow.
    let options = ScriptOptions::new().setup(|host| {
        let ctx = host.ctx();
        let outer = ctx.async_fn("outer", |ctx, args, done| {
            let hook = args.get(0);
            ctx.call_fn_val(hook, Val::UNDEFINED, &[])?;
            done.complete(7i64);
            Ok(())
        });
        host.global("OUTER_ASYNC", outer);
        Ok(())
    });
    let src = r#"
let out = 0;
module.exports = {
    run() {
        task.spawn(async () => {
            const v = await OUTER_ASYNC(() => { task.defer(() => { out += 10; }); });
            out += v;
        });
    },
    read() { return out; },
};
"#;
    let script = Script::with_options("async_reenter_sched", Sources::single(src), options);
    assert!(script.error().is_none(), "start: {:?}", script.error());
    let mut rt = Runtime::new(
        script,
        |_: &Script, _: &mut Cx<Script>| rune::el(),
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(|s, now, tx| s.poll(now, tx));
    rt.state.call("run", []).expect("run");
    rt.frame(0.016);
    assert_eq!(rt.state.query("read", []).expect("read"), Data::from(17));
}
