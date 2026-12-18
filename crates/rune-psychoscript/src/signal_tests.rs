//! Tests for host-signal listener tracking and skipping `Data::to_val` / VM entry when quiet.

use std::cell::Cell;

use crate::{Data, Script, ScriptOptions, Sources};

#[test]
fn host_signal_fire_skips_quiet_signals_and_tracks_connect_once_and_wait() {
    let options = ScriptOptions::new().with_ui(false).setup(|host| {
        let quiet = host.signal("quiet")?;
        let ev = host.signal("ev")?;
        host.global("quiet", quiet);
        host.global("ev", ev);
        Ok(())
    });
    let src = r#"
const seen = [];
const conns = [];
let detached = null;
let lastOnce = null;

module.exports = {
    badConnect() {
        try { ev.Connect(123); return false; } catch (e) { return e instanceof TypeError; }
    },
    badOnce() {
        try { ev.Once(null); return false; } catch (e) { return e instanceof TypeError; }
    },
    connect() {
        conns.push(ev.Connect((...args) => {
            seen.push("c:" + args.length + ":" + (args[0] ?? "nil"));
        }));
    },
    disconnectAll() {
        for (const c of conns) {
            c.Disconnect();
            c.Disconnect();
        }
        conns.length = 0;
    },
    connectDetached() {
        const c = ev.Connect((v) => { seen.push("d:" + v); });
        detached = c.Disconnect;
        return c.Connected;
    },
    callDetached() {
        if (detached) {
            detached();
            detached();
            detached = null;
        }
    },
    once() {
        lastOnce = ev.Once((v) => { seen.push("o:" + v); });
    },
    disconnectOnce() {
        if (lastOnce) {
            lastOnce.Disconnect();
            lastOnce.Disconnect();
            lastOnce = null;
        }
    },
    onceReregisterThenDisconnectOld() {
        let prev = null;
        prev = ev.Once((v) => {
            seen.push("o1:" + v);
            ev.Once((v2) => { seen.push("o2:" + v2); });
            prev.Disconnect();
        });
    },
    connectCancelsOnceDuringFire() {
        let o = null;
        conns.push(ev.Connect((v) => {
            seen.push("c1:" + v);
            if (o) o.Disconnect();
        }));
        o = ev.Once((v) => { seen.push("o_skip:" + v); });
    },
    waitOnce() {
        ev.Wait().then((v) => { seen.push("w:" + v); });
    },
    waitMulti() {
        ev.Wait().then((v) => { seen.push("wm:" + v[0] + ":" + v[1]); });
    },
    waitCancelled() {
        const h = task.spawn(async () => {
            await ev.Wait();
            seen.push("wc");
        });
        task.cancel(h);
    },
    onceRegistersWait() {
        ev.Once(() => {
            ev.Wait().then((v) => { seen.push("ow:" + v); });
        });
    },
    onceRegistersBareWait() {
        ev.Once(() => ev.Wait());
    },
    onceRegistersWaitChain() {
        ev.Once(() => {
            ev.Wait().then((v1) => {
                seen.push("ow1:" + v1);
                ev.Wait().then((v2) => { seen.push("ow2:" + v2); });
            });
        });
    },
    connectRegistersWait() {
        conns.push(ev.Connect(() => ev.Wait()));
    },
    drain() {
        const out = seen.join(",");
        seen.length = 0;
        return out;
    },
};
"#;
    let script = Script::with_options("signal_fire", Sources::single(src), options);
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let assert_skipped = |name: &str| {
        let calls_before = script.metrics().vm_calls;
        let built = Cell::new(0usize);
        let fired = script.fire(
            name,
            std::iter::once_with(|| {
                built.set(built.get() + 1);
                Data::from("unused")
            }),
        );
        assert!(!fired, "{name} must return false when quiet");
        assert_eq!(built.get(), 0, "{name} must not evaluate args when quiet");
        assert_eq!(
            script.metrics().vm_calls,
            calls_before,
            "{name} must not enter the VM when quiet"
        );
    };

    // Unregistered and never-subscribed signals skip immediately.
    assert_skipped("missing");
    assert_skipped("quiet");
    assert_skipped("ev");

    // Failed Connect/Once validation must not increment listener counts.
    assert_eq!(
        script.query("badConnect", []).expect("badConnect"),
        Data::Bool(true)
    );
    assert_eq!(
        script.query("badOnce", []).expect("badOnce"),
        Data::Bool(true)
    );
    assert_skipped("ev");

    // Direct `Vm::fire` also skips `session.with_ctx` and `Data::to_val` when quiet.
    {
        let vm = script.inner.vm().expect("live vm");
        let mut session = vm.session.borrow_mut();
        let before = session.allocated_bytes().total();
        let payload = Data::Bytes(vec![0u8; 1 << 20]);
        assert!(
            !vm.fire(&mut session, "quiet", std::slice::from_ref(&payload))
                .expect("quiet fire")
        );
        assert!(
            !vm.fire(&mut session, "missing", &[payload])
                .expect("missing fire")
        );
        assert_eq!(session.allocated_bytes().total(), before);
    }

    // Connect, fire, and idempotent Disconnect.
    script.call("connect", []).expect("connect");
    assert!(script.fire("ev", [Data::from("a")]));
    assert!(script.fire("ev", []));
    assert_eq!(
        script.query("drain", []).expect("drain"),
        Data::from("c:1:a,c:0:nil")
    );
    script.call("disconnectAll", []).expect("disconnectAll");
    assert_skipped("ev");

    // Detached `Disconnect()` without `this` decrements cleanly and is idempotent.
    assert_eq!(
        script
            .query("connectDetached", [])
            .expect("connectDetached"),
        Data::Bool(true)
    );
    assert!(script.fire("ev", [Data::from("x")]));
    assert_eq!(script.query("drain", []).expect("drain"), Data::from("d:x"));
    script.call("callDetached", []).expect("callDetached");
    assert_skipped("ev");

    // `Once` disconnected before firing is skipped without entering the VM.
    script.call("once", []).expect("once");
    script.call("disconnectOnce", []).expect("disconnectOnce");
    assert_skipped("ev");

    // `Once` runs once, and disconnecting the already-fired handle does not drop a newer `Once`.
    script
        .call("onceReregisterThenDisconnectOld", [])
        .expect("onceReregisterThenDisconnectOld");
    assert!(script.fire("ev", [Data::from("1")]));
    assert!(script.fire("ev", [Data::from("2")]));
    assert_eq!(
        script.query("drain", []).expect("drain"),
        Data::from("o1:1,o2:2")
    );
    assert_skipped("ev");

    // Disconnecting a `Once` from an earlier `Connect` listener during dispatch preserves counts.
    script
        .call("connectCancelsOnceDuringFire", [])
        .expect("connectCancelsOnceDuringFire");
    assert!(script.fire("ev", [Data::from("k")]));
    assert_eq!(
        script.query("drain", []).expect("drain"),
        Data::from("c1:k")
    );
    script.call("disconnectAll", []).expect("disconnectAll");
    assert_skipped("ev");

    // `Wait()` resolves on the next fire (single and multi-arg) and then returns to quiet.
    script.call("waitOnce", []).expect("waitOnce");
    assert!(script.fire("ev", [Data::from("ok")]));
    assert_eq!(
        script.query("drain", []).expect("drain"),
        Data::from("w:ok")
    );
    assert_skipped("ev");

    script.call("waitMulti", []).expect("waitMulti");
    assert!(script.fire("ev", [Data::from("p"), Data::from(7)]));
    assert_eq!(
        script.query("drain", []).expect("drain"),
        Data::from("wm:p:7")
    );
    assert_skipped("ev");

    // Cancelled `Wait()` never resumes; after at most one conservative drain fire, it stays quiet.
    script.call("waitCancelled", []).expect("waitCancelled");
    let _ = script.fire("ev", [Data::from("drain")]);
    assert_eq!(script.query("drain", []).expect("drain"), Data::from(""));
    assert_skipped("ev");

    // `Once(() => ev.Wait())` is drained during the same fire and must not leave a stale waiter.
    script
        .call("onceRegistersBareWait", [])
        .expect("onceRegistersBareWait");
    assert!(script.fire("ev", [Data::from("bare")]));
    assert_skipped("ev");
    {
        let vm = script.inner.vm().expect("live vm");
        let mut session = vm.session.borrow_mut();
        let before = session.allocated_bytes().total();
        let payload = Data::Bytes(vec![0u8; 1 << 20]);
        assert!(
            !vm.fire(&mut session, "ev", &[payload])
                .expect("quiet fire after once+wait")
        );
        assert_eq!(session.allocated_bytes().total(), before);
    }

    script
        .call("onceRegistersWait", [])
        .expect("onceRegistersWait");
    assert!(script.fire("ev", [Data::from("once-w")]));
    assert_eq!(
        script.query("drain", []).expect("drain"),
        Data::from("ow:once-w")
    );
    assert_skipped("ev");

    // A `Wait()` registered in a microtask continuation after drain remains tracked for the next fire.
    script
        .call("onceRegistersWaitChain", [])
        .expect("onceRegistersWaitChain");
    assert!(script.fire("ev", [Data::from("a")]));
    assert_eq!(
        script.query("drain", []).expect("drain"),
        Data::from("ow1:a")
    );
    assert!(script.fire("ev", [Data::from("b")]));
    assert_eq!(
        script.query("drain", []).expect("drain"),
        Data::from("ow2:b")
    );
    assert_skipped("ev");

    // `Connect(() => ev.Wait())` followed by disconnect also returns cleanly to quiet.
    script
        .call("connectRegistersWait", [])
        .expect("connectRegistersWait");
    assert!(script.fire("ev", [Data::from("cw")]));
    script.call("disconnectAll", []).expect("disconnectAll");
    assert_skipped("ev");
}

#[test]
fn overwritten_host_signal_keeps_independent_listener_tracking() {
    let options = ScriptOptions::new().with_ui(false).setup(|host| {
        let first = host.signal("dup")?;
        let second = host.signal("dup")?;
        host.global("dup1", first);
        host.global("dup2", second);
        Ok(())
    });
    let src = r#"
const seen = [];
dup1.Connect((v) => { seen.push("old:" + v); });
module.exports = {
    listenNew() {
        dup2.Connect((v) => { seen.push("new:" + v); });
    },
    drain() {
        return seen.join(",");
    },
};
"#;
    let script = Script::with_options("signal_dup", Sources::single(src), options);
    assert!(script.error().is_none(), "start: {:?}", script.error());

    let calls_before = script.metrics().vm_calls;
    assert!(!script.fire("dup", [Data::from("a")]));
    assert_eq!(script.metrics().vm_calls, calls_before);

    script.call("listenNew", []).expect("listenNew");
    assert!(script.fire("dup", [Data::from("b")]));
    assert_eq!(
        script.query("drain", []).expect("drain"),
        Data::from("new:b")
    );
}
