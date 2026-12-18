//! Regression tests for `GpuBudget` residency across `Host::hide_window` and `Host::destroyed`
//! (`KeptRunning`) vs `Host::covered`, unbudgeted hide, launchers, and `release_gpu_when_closed`
//! (#9622).

use std::sync::{Arc, RwLockWriteGuard};

use super::should_drop_images_on_unseen;
use crate::memo::memo;
use crate::pixels::{Backing, ImageAtlas, Pixels};
use crate::runtime::Waker;
use crate::window::host::app::{TypedWindowApp, WindowApp, give_back_app};
use crate::window::state::rest::{Rest, RestEffect, RestEvent, step};
use crate::{App, AppSpec, Cx, El, GpuBudget, Image, ImageCache, ImageLimits, el};

const HEAD_BYTES: u64 = 192 * 192 * 4;

struct GpuBudgetGuard {
    _scope: rune_image::GpuBudgetTestScopeGuard,
    _lock: RwLockWriteGuard<'static, ()>,
}

impl GpuBudgetGuard {
    fn lock() -> Self {
        let lock = crate::render::image_upload_offthread_tests::lock_gpu_image_test_exclusive();
        let scope = rune_image::enter_gpu_budget_test_scope();
        rune_image::reset_residency_for_test();
        rune_image::set_allowed_gpu_uploaders_for_test(Some(&[]));
        rune_image::set_mock_purgeable_for_test(true);
        Self {
            _scope: scope,
            _lock: lock,
        }
    }
}

impl Drop for GpuBudgetGuard {
    fn drop(&mut self) {
        ImageCache::set_gpu_budget(None);
        rune_image::reset_residency_for_test();
    }
}

#[derive(Default)]
struct HeroState {
    img: Option<Image>,
    raw: Option<Pixels>,
    ver: u32,
}

fn hero_view(s: &HeroState, _: &mut Cx<HeroState>) -> El {
    let px = s
        .img
        .as_ref()
        .map(|i| i.pixels().clone())
        .or_else(|| s.raw.clone());
    memo("hero", s.ver, move || {
        let mut root = el().size(192.0, 192.0);
        if let Some(p) = &px {
            root = root.pixels(p);
        }
        root
    })
}

fn noop_waker() -> Waker {
    Arc::new(|| {})
}

fn make_hero_window(img: Option<Image>, raw: Option<Pixels>) -> TypedWindowApp<HeroState> {
    let spec = AppSpec::new("HideBudget", (192.0, 192.0), HeroState::default, hero_view);
    let app = App::new(spec).init(move || HeroState { img, raw, ver: 0 });
    let mut win = TypedWindowApp::from_app(app, noop_waker());
    win.rt_mut().images.set_backing(Backing::Gpu);
    win
}

fn load_192_gpu_only(cache: &ImageCache, rgba: [u8; 4]) -> Image {
    let png = crate::tooling::test_png::encode_solid_rgba(192, 192, rgba);
    let limits = ImageLimits::new().with_gpu_only(true).with_mips(false);
    let img = cache.load_with_limits(png, limits);
    assert_eq!(img.wait(), Ok([192, 192]));
    img
}

fn finish_simulated_gpu_uploads(atlas: &mut ImageAtlas) {
    for idx in 0..atlas.pages.len() {
        if !atlas.pages[idx].is_active() {
            continue;
        }
        if let Some(up) = atlas.take_standalone_upload(idx) {
            atlas.finish_standalone_upload(idx, up);
        } else {
            atlas.drain_page_uploads(idx, false, |_, _, _, _, _| {});
        }
    }
}

fn render_frame(win: &mut TypedWindowApp<HeroState>) {
    win.with_driver(&mut |core, driver| {
        let _anim = core.frame(driver, 0.0);
    });
}

fn active_pages(win: &TypedWindowApp<HeroState>) -> usize {
    win.rt()
        .images
        .pages
        .iter()
        .filter(|p| p.is_active())
        .count()
}

fn run_unseen_transition(
    rest: &mut Rest,
    win: &mut TypedWindowApp<HeroState>,
    launcher: bool,
    release_gpu: bool,
) {
    for effect in step(rest, RestEvent::Unseen) {
        match effect {
            RestEffect::TrimUnused => {}
            RestEffect::GiveBackUnused => {
                let _stale = give_back_app(win, false, launcher);
            }
            RestEffect::GiveBackAll => {
                let _stale = give_back_app(win, true, launcher);
            }
        }
    }
    if should_drop_images_on_unseen(launcher, rune_image::gpu_budget_active()) {
        win.rt_mut().drop_images();
    }
    if release_gpu && !launcher {
        win.rt_mut().release_hidden();
    }
}

#[test]
fn should_drop_images_on_unseen_truth_table() {
    assert!(should_drop_images_on_unseen(false, false));
    assert!(!should_drop_images_on_unseen(false, true));
    assert!(!should_drop_images_on_unseen(true, false));
    assert!(!should_drop_images_on_unseen(true, true));
}

#[test]
fn hidden_budgeted_window_keeps_atlas_volatile_head_and_memos_warm() {
    let _guard = GpuBudgetGuard::lock();
    ImageCache::set_gpu_budget(Some(GpuBudget {
        resident: 4 * HEAD_BYTES,
        volatile: 4 * HEAD_BYTES,
    }));

    let cache = ImageCache::new(noop_waker());
    let img = load_192_gpu_only(&cache, [200, 80, 40, 255]);
    let img_id = img.pixels().signature().0;
    let mut win = make_hero_window(Some(img.clone()), None);
    render_frame(&mut win);
    finish_simulated_gpu_uploads(&mut win.rt_mut().images);

    let pages_before = active_pages(&win);
    assert!(pages_before >= 1);
    assert_eq!(
        rune_image::head_state_for_test(img_id),
        Some(rune_image::HeadState::Resident)
    );
    assert_eq!(img.decoded_bytes(), 0);
    assert_eq!(win.rt().commit.memo_len(), 1);
    let (_, misses_before) = win.rt().commit.memo_counts();

    let mut rest = Rest::Idle;
    run_unseen_transition(&mut rest, &mut win, false, false);

    assert_eq!(rest, Rest::Rested);
    assert_eq!(
        rune_image::head_state_for_test(img_id),
        Some(rune_image::HeadState::Volatile)
    );
    assert_eq!(ImageCache::gpu_stats().resident_bytes, 0);
    assert_eq!(ImageCache::gpu_stats().volatile_bytes, HEAD_BYTES);
    assert_eq!(active_pages(&win), pages_before);
    assert_eq!(win.rt().commit.memo_len(), 1);
    assert!(!win.rt().needs_commit());

    // A repeated unseen transition (e.g. covered -> hide_window) still preserves atlas and memos.
    run_unseen_transition(&mut rest, &mut win, false, false);
    assert_eq!(
        rune_image::head_state_for_test(img_id),
        Some(rune_image::HeadState::Volatile)
    );
    assert_eq!(active_pages(&win), pages_before);
    assert_eq!(win.rt().commit.memo_len(), 1);

    // Re-showing promotes the head back to Resident with zero CPU reload and zero memo misses.
    win.rt_mut().settle_reveal();
    rune_runtime::runtime::hooks::paint::invalidate_idle(&mut win.rt_mut().paint);
    render_frame(&mut win);
    assert_eq!(
        rune_image::head_state_for_test(img_id),
        Some(rune_image::HeadState::Resident)
    );
    assert_eq!(img.decoded_bytes(), 0);
    assert_eq!(active_pages(&win), pages_before);
    assert_eq!(win.rt().commit.memo_counts().1, misses_before);
    assert!(
        (0..win.rt().images.pages.len()).all(|idx| win
            .rt()
            .images
            .take_standalone_upload(idx)
            .is_none())
    );

    drop(win);
    drop(img);
}

#[test]
fn hiding_one_budgeted_window_matches_covered_and_leaves_sibling_resident() {
    let _guard = GpuBudgetGuard::lock();
    ImageCache::set_gpu_budget(Some(GpuBudget {
        resident: 4 * HEAD_BYTES,
        volatile: 4 * HEAD_BYTES,
    }));

    let cache = ImageCache::new(noop_waker());
    let img_a = load_192_gpu_only(&cache, [30, 120, 220, 255]);
    let img_b = load_192_gpu_only(&cache, [60, 210, 90, 255]);
    let id_a = img_a.pixels().signature().0;
    let id_b = img_b.pixels().signature().0;

    let mut hidden_win = make_hero_window(Some(img_a.clone()), None);
    let mut covered_win = make_hero_window(Some(img_b.clone()), None);
    render_frame(&mut hidden_win);
    finish_simulated_gpu_uploads(&mut hidden_win.rt_mut().images);
    render_frame(&mut covered_win);
    finish_simulated_gpu_uploads(&mut covered_win.rt_mut().images);

    let mut rest_a = Rest::Idle;
    run_unseen_transition(&mut rest_a, &mut hidden_win, false, false);
    assert_eq!(
        rune_image::head_state_for_test(id_a),
        Some(rune_image::HeadState::Volatile)
    );
    assert_eq!(
        rune_image::head_state_for_test(id_b),
        Some(rune_image::HeadState::Resident)
    );

    let mut rest_b = Rest::Idle;
    run_unseen_transition(&mut rest_b, &mut covered_win, false, false);
    assert_eq!(
        rune_image::head_state_for_test(id_a),
        rune_image::head_state_for_test(id_b)
    );
    assert_eq!(active_pages(&hidden_win), active_pages(&covered_win));
    assert_eq!(
        hidden_win.rt().commit.memo_len(),
        covered_win.rt().commit.memo_len()
    );

    drop(hidden_win);
    drop(covered_win);
    drop(img_a);
    drop(img_b);
}

#[test]
fn unbudgeted_hide_drops_images_and_release_gpu_tears_down_under_budget() {
    let _guard = GpuBudgetGuard::lock();

    // 1. Default (no GpuBudget): non-launcher hide drops atlas pages and memos immediately (#2675),
    // including when the window was already in Rest::Rested.
    ImageCache::set_gpu_budget(None);
    let raw = Pixels::from_rgba(64, 64, [180, 90, 45, 255].repeat(64 * 64));
    let mut unbudgeted = make_hero_window(None, Some(raw));
    render_frame(&mut unbudgeted);
    assert!(active_pages(&unbudgeted) >= 1);
    assert_eq!(unbudgeted.rt().commit.memo_len(), 1);
    let mut rest_rested = Rest::Rested;
    run_unseen_transition(&mut rest_rested, &mut unbudgeted, false, false);
    assert!(unbudgeted.rt().images.pages.is_empty());
    assert_eq!(unbudgeted.rt().commit.memo_len(), 0);
    assert!(unbudgeted.rt().needs_commit());
    drop(unbudgeted);

    // 2. Active GpuBudget + release_gpu_when_closed(true): Host::release() -> release_hidden()
    // still drops all image and GPU residency state.
    ImageCache::set_gpu_budget(Some(GpuBudget {
        resident: 4 * HEAD_BYTES,
        volatile: 4 * HEAD_BYTES,
    }));
    let cache = ImageCache::new(noop_waker());
    let img = load_192_gpu_only(&cache, [190, 40, 160, 255]);
    let mut releasing = make_hero_window(Some(img.clone()), None);
    render_frame(&mut releasing);
    finish_simulated_gpu_uploads(&mut releasing.rt_mut().images);
    let mut rest_rel = Rest::Idle;
    run_unseen_transition(&mut rest_rel, &mut releasing, false, true);
    assert!(releasing.rt().images.pages.is_empty());
    assert_eq!(releasing.rt().commit.memo_len(), 0);
    assert_eq!(ImageCache::gpu_stats().resident_bytes, 0);
    assert_eq!(ImageCache::gpu_stats().volatile_bytes, 0);
    drop(releasing);

    // 3. Launcher window stays warm regardless of budget or release_gpu.
    let mut launcher = make_hero_window(Some(img.clone()), None);
    render_frame(&mut launcher);
    finish_simulated_gpu_uploads(&mut launcher.rt_mut().images);
    let launcher_pages = active_pages(&launcher);
    let mut rest_l = Rest::Idle;
    run_unseen_transition(&mut rest_l, &mut launcher, true, true);
    assert_eq!(active_pages(&launcher), launcher_pages);
    assert_eq!(launcher.rt().commit.memo_len(), 1);
    drop(launcher);
    drop(img);
}
