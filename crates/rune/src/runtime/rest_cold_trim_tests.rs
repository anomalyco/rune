//! Tests for [`Tx::request_cold_trim`] and post-frame [`RuntimeCore::trim_after_view_close`].

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use crate::{Cx, El, Env, Runtime, TextStyle, Tx, col, el, memo, text};

#[derive(Default)]
struct CompanionProbe {
    trim_count: usize,
    rest_count: usize,
}

fn probe_rest(slot: &mut CompanionProbe, _: u64) {
    slot.rest_count += 1;
}

fn probe_trim(slot: &mut CompanionProbe, _: u64) {
    slot.trim_count += 1;
}

struct ColdTrimState {
    heavy_open: bool,
    probe: Rc<RefCell<Option<Weak<RefCell<CompanionProbe>>>>>,
}

fn cold_trim_view(s: &ColdTrimState, _: &mut Cx<ColdTrimState>) -> El {
    let slot = crate::runtime_slot_with_trim(
        CompanionProbe::default,
        Some(probe_rest),
        Some(probe_trim),
    );
    *s.probe.borrow_mut() = Some(Rc::downgrade(&slot));

    let mounted = memo("hdr", 1u32, || {
        el().key("hdr")
            .h(24.0)
            .child(text("Mounted workspace header").key("hdr_text"))
    });
    let close_btn = el()
        .key("close_btn")
        .size(80.0, 28.0)
        .on_press(|s: &mut ColdTrimState, tx: &mut Tx| {
            s.heavy_open = false;
            tx.instant();
            tx.request_cold_trim();
        });

    let mut root = col()
        .key("root")
        .size(800.0, 600.0)
        .child(mounted)
        .child(close_btn);
    if s.heavy_open {
        root = root.child(col().key("heavy_view").children((0..240).map(|i| {
            memo(format!("hr{i}"), i, move || {
                el().key(format!("hr{i}"))
                    .h(20.0)
                    .child(text(format!("Code review line {i:04}: fn handle_request() -> Result<(), Error>")))
            })
        })));
    }
    root
}

#[test]
fn tx_request_cold_trim_reclaims_sub_4mib_stale_layouts_and_cold_memos_without_disturbing_mounted() {
    let probe_holder: Rc<RefCell<Option<Weak<RefCell<CompanionProbe>>>>> =
        Rc::new(RefCell::new(None));
    let mut rt = Runtime::new(
        ColdTrimState {
            heavy_open: true,
            probe: Rc::clone(&probe_holder),
        },
        cold_trim_view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.core().commit.memo_len() >= 241);

    // Seed additional shaped layouts on the heavy-view commit up to ~1.7 MiB on desktop
    // (strictly below the 2 MiB STALE_BYTES ceiling including map_bytes so normal active trims retain them).
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    let target_bytes: u64 = 1_700_000;
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    let target_bytes: u64 = 160 << 10;
    {
        let text_sys = &mut rt.core_mut().text;
        let style = TextStyle::new(14.0, 400.0);
        let body = "let value = compute_diff_hunk(line_index, &source_buffer, &target_buffer); ";
        let mut i = 0usize;
        while text_sys.cached_layout_bytes() < target_bytes {
            let s = format!("heavy_code_{i:04}: {body}{body}{body}{body}");
            drop(text_sys.layout_rich(&s, &[], style, 1.0, Some(640.0)));
            i += 1;
        }
        text_sys.end_commit();
    }

    // Close the heavy view via a normal handler calling `Tx::request_cold_trim()` and commit the
    // compact mounted view.
    rt.click("close_btn");
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.heavy_open);
    assert!(rt.core().tree.nodes.len() < 16, "heavy view unmounted cleanly");

    let stale_before = rt.core().text.cached_layout_bytes();
    assert!(
        stale_before >= target_bytes,
        "stale layouts stay cached right after close commit ({stale_before})",
    );
    let memo_before = rt.core().commit.memo_len();
    assert!(
        memo_before >= 100,
        "closed view memos remain in cold grace before cold trim ({memo_before})",
    );

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    {
        assert!(
            stale_before <= (2 << 20),
            "test fixture stays below 2 MiB STALE_BYTES ({stale_before})",
        );
        // Confirm periodic active trim_unused does NOT evict these sub-2 MiB layouts or cold memos.
        rt.core_mut().trim_unused();
        assert_eq!(rt.core().text.cached_layout_bytes(), stale_before);
        assert_eq!(rt.core().commit.memo_len(), memo_before);
    }

    let companion = probe_holder
        .borrow()
        .as_ref()
        .and_then(Weak::upgrade)
        .expect("companion slot initialized");
    let trims_before = companion.borrow().trim_count;
    let commits_before = rt.stats.commits;

    // Post-frame host hook consumes the `Tx::request_cold_trim()` latch once.
    assert!(
        rt.core_mut().apply_pending_cold_trim(),
        "Tx::request_cold_trim must latch pending cold trim",
    );
    assert!(
        !rt.core_mut().apply_pending_cold_trim(),
        "cold trim flag must clear once applied",
    );

    let stale_after = rt.core().text.cached_layout_bytes();
    assert!(
        stale_after <= (512 << 10) + (64 << 10),
        "cold trim must reclaim ~3.85 MiB stale layouts down to <= 512 KiB floor (before={stale_before}, after={stale_after})",
    );
    assert_eq!(
        rt.core().commit.memo_len(),
        1,
        "cold trim must flush all cold memos while preserving the live mounted header memo",
    );
    assert_eq!(
        companion.borrow().trim_count,
        trims_before + 1,
        "cold trim must invoke registered companion trim_unused hooks",
    );
    assert_eq!(
        companion.borrow().rest_count,
        0,
        "cold trim must not fire full idle rest hooks",
    );
    assert!(!rt.core().commit.dirty, "cold trim must not mark the view dirty");
    assert_eq!(rt.stats.commits, commits_before, "cold trim must not trigger a commit");

    // Mounted view stays intact with zero rebuild on the following frame.
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.stats.commits, commits_before,
        "mounted view must remain valid without rebuilding after cold trim",
    );
    assert_eq!(rt.core().commit.memo_len(), 1);
}

#[test]
fn idle_rest_defers_eager_scroll_overscan_text_layouts_and_rematerializes_on_scroll() {
    use crate::ScrollSpec;

    fn list_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(320.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..80).map(|i| {
                el().key(format!("row-{i}"))
                    .h(40.0)
                    .w_full()
                    .child(text(format!("Eager scroll row {i:02} body text")).key(format!("t-{i}")))
            }))
    }

    let mut rt = Runtime::new((), list_view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.core().commit.eager_scroll_cull.is_empty());

    let cached_before = rt.core().text.cached_layout_count();
    let held_before = rt
        .core()
        .tree
        .nodes
        .iter()
        .filter(|n| n.text_layout().is_some())
        .count();
    assert!(held_before >= 8, "initial frame materializes visible + overscan rows: {held_before}");

    rt.rest();
    assert!(!rt.stale(), "idle rest must not mark the runtime stale");
    let held_after = rt
        .core()
        .tree
        .nodes
        .iter()
        .filter(|n| n.text_layout().is_some())
        .count();
    assert!(
        held_after < held_before,
        "idle rest must drop unseen overscan TextLayouts (before={held_before}, after={held_after})",
    );
    assert!(
        rt.core().text.cached_layout_count() < cached_before,
        "idle rest must evict dropped overscan layouts from TextSystem cache (before={cached_before}, after={})",
        rt.core().text.cached_layout_count(),
    );

    // Scrolling into the deferred overscan band immediately re-materializes rows before paint.
    rt.wheel(160.0, 100.0, -6.0);
    rt.frame(1.0 / 60.0);
    let visible_without_layout = rt
        .core()
        .tree
        .nodes
        .iter()
        .enumerate()
        .filter(|&(i, n)| {
            rt.core().paint.seen().get(i).copied().unwrap_or(false)
                && n.text().is_some()
                && n.text_layout().is_none()
        })
        .count();
    assert_eq!(visible_without_layout, 0, "re-entering scrolled rows must paint with zero blank text");
}
