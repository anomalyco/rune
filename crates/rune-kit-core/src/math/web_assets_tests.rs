use std::sync::Arc;

use rune::machine::{Attempt, Effects};

use super::*;

fn expect_fetch(effect: &AssetEffect) -> (MathAsset, Attempt, &str) {
    match effect {
        AssetEffect::Fetch { asset, attempt, url } => (*asset, *attempt, url.as_str()),
        other => panic!("expected Fetch effect, got {other:?}"),
    }
}

#[test]
fn default_state_is_unloaded_with_math_base_url_and_zero_loaded_bytes() {
    let m = AssetMachine::default();
    assert_eq!(m.base_url(), DEFAULT_BASE_URL);
    assert_eq!(m.asset_url(MathAsset::Wasm), "math/ratex-math.wasm.deflate");
    assert_eq!(m.asset_url(MathAsset::Fonts), "math/katex-fonts.pack.deflate");
    assert_eq!(*m.state(MathAsset::Wasm), AssetState::Unloaded);
    assert_eq!(*m.state(MathAsset::Fonts), AssetState::Unloaded);
    assert_eq!(MathAsset::Wasm.index(), 0);
    assert_eq!(MathAsset::Fonts.index(), 1);
    assert!(m.is_unloaded());
    assert_eq!(m.status(), BundleStatus::Pending);
    assert!(!m.is_failed());
    assert!(m.wasm_bytes().is_none());
    assert!(m.fonts_bytes().is_none());
    assert_eq!(m.loaded_bytes(), 0);
}

#[test]
fn ensure_loaded_fetches_both_once_and_emits_ready_after_both_arrive_in_either_order() {
    for reverse_order in [false, true] {
        let mut m = AssetMachine::default();
        let fx: Vec<_> = m.step(AssetEvent::EnsureLoaded).into_iter().collect();
        assert_eq!(fx.len(), 2);
        let (a0, wasm_att, wasm_url) = expect_fetch(&fx[0]);
        let (a1, fonts_att, fonts_url) = expect_fetch(&fx[1]);
        assert_eq!(a0, MathAsset::Wasm);
        assert_eq!(a1, MathAsset::Fonts);
        assert_ne!(wasm_att, fonts_att);
        assert_eq!(wasm_url, "math/ratex-math.wasm.deflate");
        assert_eq!(fonts_url, "math/katex-fonts.pack.deflate");
        assert_eq!(*m.state(MathAsset::Wasm), AssetState::Loading { attempt: wasm_att });
        assert_eq!(*m.state(MathAsset::Fonts), AssetState::Loading { attempt: fonts_att });
        assert_eq!(m.status(), BundleStatus::Pending);

        // Repeat EnsureLoaded while Loading does not re-issue fetches.
        assert_eq!(m.step(AssetEvent::EnsureLoaded), Effects::none());

        let wasm_data: Arc<[u8]> = Arc::from([1u8, 2, 3, 4]);
        let fonts_data: Arc<[u8]> = Arc::from([5u8, 6, 7]);

        let (first, second) = if reverse_order {
            (
                AssetEvent::Fetched {
                    asset: MathAsset::Fonts,
                    attempt: fonts_att,
                    bytes: Some(Arc::clone(&fonts_data)),
                },
                AssetEvent::Fetched { asset: MathAsset::Wasm, attempt: wasm_att, bytes: Some(Arc::clone(&wasm_data)) },
            )
        } else {
            (
                AssetEvent::Fetched { asset: MathAsset::Wasm, attempt: wasm_att, bytes: Some(Arc::clone(&wasm_data)) },
                AssetEvent::Fetched {
                    asset: MathAsset::Fonts,
                    attempt: fonts_att,
                    bytes: Some(Arc::clone(&fonts_data)),
                },
            )
        };

        assert_eq!(m.step(first), Effects::none());
        assert_eq!(m.status(), BundleStatus::Pending);

        assert_eq!(m.step(second), Effects::one(AssetEffect::AssetsReady));
        assert_eq!(m.status(), BundleStatus::Ready);
        assert!(!m.is_failed());
        assert_eq!(m.wasm_bytes().as_deref(), Some(wasm_data.as_ref()));
        assert_eq!(m.fonts_bytes().as_deref(), Some(fonts_data.as_ref()));
        assert_eq!(m.loaded_bytes(), wasm_data.len() + fonts_data.len());

        // Repeat EnsureLoaded while Ready is a no-op.
        assert_eq!(m.step(AssetEvent::EnsureLoaded), Effects::none());
    }
}

#[test]
fn offline_or_404_failure_transitions_once_and_drops_partial_bytes() {
    // Case A: wasm fails first, then fonts arrives later -> single AssetsFailed, 0 bytes retained.
    let mut m = AssetMachine::default();
    let fx: Vec<_> = m.step(AssetEvent::EnsureLoaded).into_iter().collect();
    let (_, wasm_att, _) = expect_fetch(&fx[0]);
    let (_, fonts_att, _) = expect_fetch(&fx[1]);

    assert_eq!(
        m.step(AssetEvent::Fetched { asset: MathAsset::Wasm, attempt: wasm_att, bytes: None }),
        Effects::one(AssetEffect::AssetsFailed)
    );
    assert!(m.is_failed());
    assert_eq!(m.status(), BundleStatus::Failed);
    assert_eq!(m.step(AssetEvent::EnsureLoaded), Effects::none());

    // Sibling arriving after failure does not emit a second failure or pin bytes in RAM.
    assert_eq!(
        m.step(AssetEvent::Fetched { asset: MathAsset::Fonts, attempt: fonts_att, bytes: Some(Arc::from([9u8; 64])) }),
        Effects::none()
    );
    assert!(m.is_failed());
    assert_eq!(m.loaded_bytes(), 0);

    // Case B: fonts arrives first, then wasm fails -> partial fonts bytes are dropped.
    let mut m = AssetMachine::default();
    let fx: Vec<_> = m.step(AssetEvent::EnsureLoaded).into_iter().collect();
    let (_, wasm_att, _) = expect_fetch(&fx[0]);
    let (_, fonts_att, _) = expect_fetch(&fx[1]);

    assert_eq!(
        m.step(AssetEvent::Fetched { asset: MathAsset::Fonts, attempt: fonts_att, bytes: Some(Arc::from([7u8; 32])) }),
        Effects::none()
    );
    assert_eq!(m.loaded_bytes(), 32);

    assert_eq!(
        m.step(AssetEvent::Fetched { asset: MathAsset::Wasm, attempt: wasm_att, bytes: None }),
        Effects::one(AssetEffect::AssetsFailed)
    );
    assert!(m.is_failed());
    assert_eq!(m.loaded_bytes(), 0);
    assert!(m.fonts_bytes().is_none());

    // Case C: empty 0-byte payload is rejected as failure.
    let mut m = AssetMachine::default();
    let fx: Vec<_> = m.step(AssetEvent::EnsureLoaded).into_iter().collect();
    let (_, wasm_att, _) = expect_fetch(&fx[0]);
    let (_, fonts_att, _) = expect_fetch(&fx[1]);
    assert_eq!(
        m.step(AssetEvent::Fetched { asset: MathAsset::Wasm, attempt: wasm_att, bytes: Some(Arc::from([0u8; 0])) }),
        Effects::one(AssetEffect::AssetsFailed)
    );
    assert_eq!(
        m.step(AssetEvent::Fetched { asset: MathAsset::Fonts, attempt: fonts_att, bytes: None }),
        Effects::none()
    );
}

#[test]
fn decode_failed_transitions_ready_bundle_to_failed_and_releases_sibling_bytes() {
    for corrupt in [MathAsset::Wasm, MathAsset::Fonts] {
        let mut m = AssetMachine::default();
        let fx: Vec<_> = m.step(AssetEvent::EnsureLoaded).into_iter().collect();
        let (_, wasm_att, _) = expect_fetch(&fx[0]);
        let (_, fonts_att, _) = expect_fetch(&fx[1]);
        assert_eq!(
            m.step(AssetEvent::Fetched {
                asset: MathAsset::Wasm,
                attempt: wasm_att,
                bytes: Some(Arc::from([1u8; 16])),
            }),
            Effects::none()
        );
        assert_eq!(
            m.step(AssetEvent::Fetched {
                asset: MathAsset::Fonts,
                attempt: fonts_att,
                bytes: Some(Arc::from([2u8; 24])),
            }),
            Effects::one(AssetEffect::AssetsReady)
        );
        assert_eq!(m.loaded_bytes(), 40);

        assert_eq!(m.step(AssetEvent::DecodeFailed { asset: corrupt }), Effects::one(AssetEffect::AssetsFailed));
        assert!(m.is_failed());
        assert_eq!(m.status(), BundleStatus::Failed);
        assert_eq!(m.loaded_bytes(), 0);
        assert_eq!(m.step(AssetEvent::DecodeFailed { asset: corrupt }), Effects::none());
        assert!(!m.is_unloaded());
    }
}

#[test]
fn worker_init_failed_feeds_wasm_decode_failed_and_recovers_on_base_url_change() {
    use super::super::worker_machine::{Effect as WorkerEffect, Event as WorkerEvent, Machine as WorkerMachine};

    let mut assets = AssetMachine::default();
    let mut worker = WorkerMachine::<u32>::default();

    let fx: Vec<_> = assets.step(AssetEvent::EnsureLoaded).into_iter().collect();
    let (_, wasm_att, _) = expect_fetch(&fx[0]);
    let (_, fonts_att, _) = expect_fetch(&fx[1]);
    assert_eq!(
        assets.step(AssetEvent::Fetched {
            asset: MathAsset::Wasm,
            attempt: wasm_att,
            bytes: Some(Arc::from([1u8; 8])),
        }),
        Effects::none()
    );
    assert_eq!(
        assets.step(AssetEvent::Fetched {
            asset: MathAsset::Fonts,
            attempt: fonts_att,
            bytes: Some(Arc::from([2u8; 8])),
        }),
        Effects::one(AssetEffect::AssetsReady)
    );
    assert!(!assets.is_unloaded());

    // Enqueue a job; worker starts and reports InitFailed (corrupt wasm rejected by instantiate).
    let spawn_fx: Vec<_> = worker.step(WorkerEvent::Enqueue { job: 1, now: 0.0 }).into_iter().collect();
    let WorkerEffect::Spawn { worker: w_id } = spawn_fx[0] else { panic!() };
    let init_fx: Vec<_> = worker.step(WorkerEvent::InitFailed { worker: w_id, now: 5.0 }).into_iter().collect();
    assert!(init_fx.iter().any(|e| matches!(e, WorkerEffect::Kill { worker: id } if *id == w_id)));

    // Driver maps active InitFailed -> AssetEvent::DecodeFailed { asset: MathAsset::Wasm }.
    assert_eq!(
        assets.step(AssetEvent::DecodeFailed { asset: MathAsset::Wasm }),
        Effects::one(AssetEffect::AssetsFailed)
    );
    assert!(assets.is_failed());
    assert_eq!(assets.loaded_bytes(), 0);
    // Subsequent EnsureLoaded stays failed (no repeated re-inflation / worker respawn loop).
    assert_eq!(assets.step(AssetEvent::EnsureLoaded), Effects::none());

    // Reconfiguring the base URL resets both machines cleanly for retry.
    assert_eq!(worker.reset(), (None, Vec::new()));
    assert_eq!(assets.step(AssetEvent::SetBaseUrl("/fixed/math".into())), Effects::none());
    assert!(assets.is_unloaded());
    assert!(!assets.is_failed());
    let retry_fx: Vec<_> = assets.step(AssetEvent::EnsureLoaded).into_iter().collect();
    assert_eq!(retry_fx.len(), 2);
    assert_eq!(expect_fetch(&retry_fx[0]).2, "/fixed/math/ratex-math.wasm.deflate");
}

#[test]
fn base_url_normalization_and_reconfiguration_fence_stale_attempts() {
    assert_eq!(normalize_base_url("math"), "math/");
    assert_eq!(normalize_base_url("math/"), "math/");
    assert_eq!(normalize_base_url("/assets/math"), "/assets/math/");
    assert_eq!(normalize_base_url("/assets/math/"), "/assets/math/");
    assert_eq!(normalize_base_url("  ./static/math  "), "./static/math/");
    assert_eq!(normalize_base_url("https://cdn.example.com/math"), "https://cdn.example.com/math/");
    assert_eq!(normalize_base_url(""), "");
    assert_eq!(normalize_base_url("   "), "");
    assert_eq!(normalize_base_url("/"), "/");

    // Public setter compiles and is a safe no-op on native targets.
    super::super::set_web_math_base_url("/custom/math");

    // Reconfiguring before any math renders stays Unloaded (zero eager fetch).
    let mut m = AssetMachine::default();
    assert_eq!(m.step(AssetEvent::SetBaseUrl("/static/math".into())), Effects::none());
    assert_eq!(m.base_url(), "/static/math/");
    assert_eq!(*m.state(MathAsset::Wasm), AssetState::Unloaded);

    // Same normalized URL is a no-op.
    assert_eq!(m.step(AssetEvent::SetBaseUrl("/static/math/".into())), Effects::none());

    // Starting fetches uses the configured base URL.
    let fx1: Vec<_> = m.step(AssetEvent::EnsureLoaded).into_iter().collect();
    let (_, old_wasm, u1) = expect_fetch(&fx1[0]);
    let (_, old_fonts, u2) = expect_fetch(&fx1[1]);
    assert_eq!(u1, "/static/math/ratex-math.wasm.deflate");
    assert_eq!(u2, "/static/math/katex-fonts.pack.deflate");

    // Changing base URL mid-flight re-issues fetches with fresh Attempts.
    let fx2: Vec<_> = m.step(AssetEvent::SetBaseUrl("https://cdn.example.com/m".into())).into_iter().collect();
    assert_eq!(fx2.len(), 2);
    let (_, new_wasm, u3) = expect_fetch(&fx2[0]);
    let (_, new_fonts, u4) = expect_fetch(&fx2[1]);
    assert_ne!(old_wasm, new_wasm);
    assert_ne!(old_fonts, new_fonts);
    assert_eq!(u3, "https://cdn.example.com/m/ratex-math.wasm.deflate");
    assert_eq!(u4, "https://cdn.example.com/m/katex-fonts.pack.deflate");

    // Stale responses from old attempts (or fabricated attempts) change nothing.
    for stale in [
        AssetEvent::Fetched { asset: MathAsset::Wasm, attempt: old_wasm, bytes: None },
        AssetEvent::Fetched { asset: MathAsset::Fonts, attempt: old_fonts, bytes: Some(Arc::from([1u8])) },
        AssetEvent::Fetched { asset: MathAsset::Wasm, attempt: Attempt(999), bytes: Some(Arc::from([2u8])) },
    ] {
        assert_eq!(m.step(stale), Effects::none());
    }
    assert_eq!(m.status(), BundleStatus::Pending);

    // New attempts fail -> changing base URL resets Failed back to Unloaded for retry.
    assert_eq!(
        m.step(AssetEvent::Fetched { asset: MathAsset::Wasm, attempt: new_wasm, bytes: None }),
        Effects::one(AssetEffect::AssetsFailed)
    );
    assert!(m.is_failed());
    assert_eq!(m.step(AssetEvent::SetBaseUrl("".into())), Effects::none());
    assert!(!m.is_failed());
    assert_eq!(m.asset_url(MathAsset::Wasm), WASM_ASSET_FILE);
    assert_eq!(m.asset_url(MathAsset::Fonts), FONTS_ASSET_FILE);
    let fx3: Vec<_> = m.step(AssetEvent::EnsureLoaded).into_iter().collect();
    assert_eq!(fx3.len(), 2);
    let (_, retry_wasm, _) = expect_fetch(&fx3[0]);
    let (_, retry_fonts, _) = expect_fetch(&fx3[1]);
    assert_eq!(
        m.step(AssetEvent::Fetched { asset: MathAsset::Wasm, attempt: retry_wasm, bytes: Some(Arc::from([1u8, 2])) }),
        Effects::none()
    );
    assert_eq!(
        m.step(AssetEvent::Fetched { asset: MathAsset::Fonts, attempt: retry_fonts, bytes: Some(Arc::from([3u8, 4])) }),
        Effects::one(AssetEffect::AssetsReady)
    );
    assert_eq!(m.status(), BundleStatus::Ready);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn font_store_loader_validates_deflated_pack_and_rejects_corrupt_or_html_bytes() {
    assert!(super::super::raster::load_font_store_from_deflate(&[]).is_none());
    assert!(super::super::raster::load_font_store_from_deflate(b"<!doctype html><html>404</html>").is_none());
    assert!(super::super::raster::load_font_store_from_deflate(&[0xffu8; 64]).is_none());
    assert!(
        super::super::raster::load_font_store_from_deflate(super::super::raster::KATEX_FONTS_PACK_DEFLATE).is_some()
    );
}

#[test]
fn stamped_math_urls_apply_while_unloaded_and_explicit_set_base_url_always_wins() {
    // Stamped URLs apply before EnsureLoaded (including partial stamping).
    let mut m = AssetMachine::default();
    assert!(m.can_apply_stamped_urls());
    assert!(!m.base_url_changes_effective_urls(DEFAULT_BASE_URL));
    assert!(!m.apply_stamped_urls(None, Some("   ")));
    assert!(m.apply_stamped_urls(
        Some("  math/ratex-math.a1b2c3d4.wasm.deflate  "),
        Some("math/katex-fonts.e5f6a7b8.pack.deflate"),
    ));
    assert!(m.base_url_changes_effective_urls(DEFAULT_BASE_URL));
    assert_eq!(m.asset_url(MathAsset::Wasm), "math/ratex-math.a1b2c3d4.wasm.deflate");
    assert_eq!(m.asset_url(MathAsset::Fonts), "math/katex-fonts.e5f6a7b8.pack.deflate");

    let fx: Vec<_> = m.step(AssetEvent::EnsureLoaded).into_iter().collect();
    assert_eq!(fx.len(), 2);
    assert_eq!(expect_fetch(&fx[0]).2, "math/ratex-math.a1b2c3d4.wasm.deflate");
    assert_eq!(expect_fetch(&fx[1]).2, "math/katex-fonts.e5f6a7b8.pack.deflate");

    // Once Loading, apply_stamped_urls is ignored.
    assert!(!m.can_apply_stamped_urls());
    assert!(!m.apply_stamped_urls(Some("math/other.wasm.deflate"), None));
    assert_eq!(m.asset_url(MathAsset::Wasm), "math/ratex-math.a1b2c3d4.wasm.deflate");

    // Explicit SetBaseUrl (even to the default "math/") overrides stamped URLs and re-fetches.
    let reset_fx: Vec<_> = m.step(AssetEvent::SetBaseUrl("math/".into())).into_iter().collect();
    assert_eq!(reset_fx.len(), 2);
    assert_eq!(expect_fetch(&reset_fx[0]).2, "math/ratex-math.wasm.deflate");
    assert_eq!(expect_fetch(&reset_fx[1]).2, "math/katex-fonts.pack.deflate");
    assert!(!m.base_url_changes_effective_urls(DEFAULT_BASE_URL));
    assert!(!m.can_apply_stamped_urls());

    // Setting unchanged default "math/" during an unstamped in-flight fetch must NOT report a
    // URL change or discard active attempts (regression guard against aborting without replacement).
    let mut in_flight = AssetMachine::default();
    let start_fx: Vec<_> = in_flight.step(AssetEvent::EnsureLoaded).into_iter().collect();
    let (_, wasm_attempt, _) = expect_fetch(&start_fx[0]);
    let (_, fonts_attempt, _) = expect_fetch(&start_fx[1]);
    assert!(!in_flight.base_url_changes_effective_urls(DEFAULT_BASE_URL));
    assert_eq!(in_flight.step(AssetEvent::SetBaseUrl("math".into())), Effects::none());
    assert!(!in_flight.can_apply_stamped_urls());
    assert_eq!(*in_flight.state(MathAsset::Wasm), AssetState::Loading { attempt: wasm_attempt });
    assert_eq!(*in_flight.state(MathAsset::Fonts), AssetState::Loading { attempt: fonts_attempt });
    // Original attempts still complete cleanly into Ready.
    assert_eq!(
        in_flight.step(AssetEvent::Fetched {
            asset: MathAsset::Wasm,
            attempt: wasm_attempt,
            bytes: Some(Arc::from([1u8, 2])),
        }),
        Effects::none()
    );
    assert_eq!(
        in_flight.step(AssetEvent::Fetched {
            asset: MathAsset::Fonts,
            attempt: fonts_attempt,
            bytes: Some(Arc::from([3u8, 4])),
        }),
        Effects::one(AssetEffect::AssetsReady)
    );

    // Explicit SetBaseUrl before any stamped lookup prevents stamped URLs from applying.
    let mut custom = AssetMachine::default();
    assert!(!custom.base_url_changes_effective_urls(DEFAULT_BASE_URL));
    assert_eq!(custom.step(AssetEvent::SetBaseUrl("math".into())), Effects::none());
    assert!(!custom.base_url_changes_effective_urls(DEFAULT_BASE_URL));
    assert!(!custom.can_apply_stamped_urls());
    assert!(!custom.apply_stamped_urls(
        Some("math/ratex-math.deadbeef.wasm.deflate"),
        Some("math/katex-fonts.deadbeef.pack.deflate"),
    ));
    assert_eq!(custom.asset_url(MathAsset::Wasm), "math/ratex-math.wasm.deflate");
    assert_eq!(custom.asset_url(MathAsset::Fonts), "math/katex-fonts.pack.deflate");

    // Partial stamping uses the stamped URL for one asset and base_url join for the other.
    let mut partial = AssetMachine::default();
    assert!(partial.apply_stamped_urls(Some("math/ratex-math.11223344.wasm.deflate"), None));
    assert!(partial.base_url_changes_effective_urls(DEFAULT_BASE_URL));
    assert_eq!(partial.asset_url(MathAsset::Wasm), "math/ratex-math.11223344.wasm.deflate");
    assert_eq!(partial.asset_url(MathAsset::Fonts), "math/katex-fonts.pack.deflate");

    // Stamped URLs that already match a new base URL + filename must NOT restart active fetches.
    let mut same_effective = AssetMachine::default();
    assert!(same_effective.apply_stamped_urls(
        Some("/cdn/math/ratex-math.wasm.deflate"),
        Some("/cdn/math/katex-fonts.pack.deflate"),
    ));
    let stamped_fx: Vec<_> = same_effective.step(AssetEvent::EnsureLoaded).into_iter().collect();
    let (_, a_wasm, _) = expect_fetch(&stamped_fx[0]);
    let (_, a_fonts, _) = expect_fetch(&stamped_fx[1]);
    assert!(!same_effective.base_url_changes_effective_urls("/cdn/math/"));
    assert_eq!(same_effective.step(AssetEvent::SetBaseUrl("/cdn/math".into())), Effects::none());
    assert_eq!(same_effective.base_url(), "/cdn/math/");
    assert_eq!(same_effective.asset_url(MathAsset::Wasm), "/cdn/math/ratex-math.wasm.deflate");
    assert_eq!(same_effective.asset_url(MathAsset::Fonts), "/cdn/math/katex-fonts.pack.deflate");
    assert_eq!(*same_effective.state(MathAsset::Wasm), AssetState::Loading { attempt: a_wasm });
    assert_eq!(*same_effective.state(MathAsset::Fonts), AssetState::Loading { attempt: a_fonts });
}

#[test]
fn sha256_hex_matches_known_vectors_and_rejects_tampering() {
    let empty_hex = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let abc_hex = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert!(matches_sha256_hex(b"", empty_hex));
    assert!(matches_sha256_hex(b"abc", abc_hex));
    assert!(!matches_sha256_hex(b"abb", abc_hex));
    assert!(!matches_sha256_hex(b"abcd", abc_hex));
    assert!(!matches_sha256_hex(b"abc", &abc_hex[..63]));
    assert!(!matches_sha256_hex(b"abc", empty_hex));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn verify_asset_sha256_accepts_committed_assets_and_rejects_tampering() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let wasm = std::fs::read(root.join("assets/math/ratex-math.wasm.deflate")).expect("read math wasm");
    let fonts = std::fs::read(root.join("assets/math/katex-fonts.pack.deflate")).expect("read katex fonts");

    assert!(verify_asset_sha256(MathAsset::Wasm, &wasm));
    assert!(verify_asset_sha256(MathAsset::Fonts, &fonts));
    assert!(!verify_asset_sha256(MathAsset::Wasm, &fonts));
    assert!(!verify_asset_sha256(MathAsset::Fonts, &wasm));
    assert!(!verify_asset_sha256(MathAsset::Wasm, &[]));
    assert!(!verify_asset_sha256(MathAsset::Fonts, &[]));

    for (asset, bytes) in [(MathAsset::Wasm, &wasm), (MathAsset::Fonts, &fonts)] {
        let mut flip_first = bytes.clone();
        flip_first[0] ^= 0x01;
        assert!(!verify_asset_sha256(asset, &flip_first));

        let mut flip_last = bytes.clone();
        let last = flip_last.len() - 1;
        flip_last[last] ^= 0x01;
        assert!(!verify_asset_sha256(asset, &flip_last));

        assert!(!verify_asset_sha256(asset, &bytes[..last]));

        let mut extended = bytes.clone();
        extended.push(0x00);
        assert!(!verify_asset_sha256(asset, &extended));
    }
}
