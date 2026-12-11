use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rune::{Color, Cx, El, Env, Runtime, col, el};

use super::*;

static FX_TEST_LOCK: Mutex<()> = Mutex::new(());

const SLOT_A: u32 = 301;
const SLOT_B: u32 = 302;

fn apply_slot_a(node: El) -> El {
    node.effect(SLOT_A)
        .effect_bleed(8.0)
        .effect_data([0.5, 1.5, 2.5, 3.5])
        .effect_fallback(Color::WHITE)
}

fn apply_slot_b_overlay(node: El) -> El {
    node.effect_backdrop(true).effect_applies_opacity(true)
}

struct UninstallGuard(&'static str);

impl Drop for UninstallGuard {
    fn drop(&mut self) {
        uninstall(self.0);
    }
}

#[test]
fn fx_from_fn_and_composition_match_direct_effect_slots_in_headless_runtime() {
    struct App {
        fx: Fx,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .size(200.0, 100.0)
            .child(s.fx.apply(el().key("target").size(80.0, 40.0)))
    }

    fn direct_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 100.0).child(
            el().key("target")
                .size(80.0, 40.0)
                .effect(SLOT_A)
                .effect_bleed(8.0)
                .effect_data([0.5, 1.5, 2.5, 3.5])
                .effect_fallback(Color::WHITE)
                .effect_backdrop(true)
                .effect_applies_opacity(true),
        )
    }

    let fx_ptr: FxFn = apply_slot_a;
    let composed = Fx::identity()
        .then(Fx::from_fn(fx_ptr))
        .then(Fx::from_fn(apply_slot_b_overlay));
    assert!(!composed.is_identity());
    assert!(Fx::identity().is_identity());

    let mut rt_fx = Runtime::new(App { fx: composed }, view, (200.0, 100.0), Env::new(true, 1.0));
    let mut rt_direct = Runtime::new((), direct_view, (200.0, 100.0), Env::new(true, 1.0));

    rt_fx.frame(0.0);
    rt_direct.frame(0.0);

    let slot_fx = rt_fx.effect_slot(SLOT_A).expect("Fx::from_fn slot");
    let slot_direct = rt_direct.effect_slot(SLOT_A).expect("direct slot");
    assert_eq!(slot_fx.mark, slot_direct.mark);
    assert_eq!(slot_fx.rect, slot_direct.rect);
    assert_eq!(slot_fx.data, slot_direct.data);
    assert_eq!(slot_fx.scale, slot_direct.scale);

    // Fx::slot convenience attaches El::effect(mark) directly.
    let mut rt_slot = Runtime::new(
        App { fx: Fx::slot(SLOT_B) },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_slot.frame(0.0);
    assert!(rt_slot.effect_slot(SLOT_B).is_some());
}

#[test]
fn runtime_named_fx_falls_back_before_install_and_wakes_on_install() {
    let _guard = FX_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    const NAME: &str = "test-runtime-glow";
    let _cleanup = UninstallGuard(NAME);
    uninstall(NAME);

    let client = FxClient::new();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    client.set_waker(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::SeqCst);
    }));
    assert!(!client.changed());
    assert!(!is_installed(NAME));

    fn named_view(_: &(), _: &mut Cx<()>) -> El {
        let fx = Fx::named(NAME);
        col()
            .size(160.0, 80.0)
            .child(fx.apply(el().key("card").size(80.0, 40.0)))
    }

    let mut rt = Runtime::new((), named_view, (160.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.effect_slot(SLOT_A).is_none(), "no effect slot before install");

    let gen_before = generation();
    install_fn(NAME, apply_slot_a);
    assert!(generation() > gen_before);
    assert!(is_installed(NAME));
    assert!(client.changed());
    assert!(!client.changed());
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let slot = rt.effect_slot(SLOT_A).expect("effect slot appears after runtime install");
    assert_eq!(slot.data, [0.5, 1.5, 2.5, 3.5]);

    assert!(uninstall(NAME));
    assert!(!is_installed(NAME));
    assert!(client.changed());
    assert_eq!(wakes.load(Ordering::SeqCst), 2);

    rt.invalidate();
    rt.frame(2.0 / 60.0);
    assert!(rt.effect_slot(SLOT_A).is_none(), "falls back cleanly after uninstall");
}