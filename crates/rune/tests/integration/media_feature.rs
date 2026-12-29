//! Compile and manifest guards for Rune's default-on `media` feature:
//! - Default builds keep `rune-media-surface`, `rune-media-av`, `NativeSurface`, `Player`,
//!   `El::native_surface`, and `El::video` enabled with zero breaking changes.
//! - `rune-render` never depends on `rune-media-*` (it exposes a `media = []` hook seam so all
//!   crates compile in parallel), `rune-runtime` depends only on `rune-media-surface` (never
//!   `rune-media-av`), and opting out via `default-features = false` omits both media crates
//!   from `rune` (including when `metal-backend` is enabled), while preserving `SurfaceFit`,
//!   `SurfacePlace`, `ColorInfo`, `capture_color_info`, `El::pixels_fit`, `El::surface_anchor`,
//!   `El::surface_unscaled`, and the `El`/`Tx` size contracts.

use rune::image::{Matrix, Transfer};
use rune::{Align, ColorGamut, ColorInfo, Pixels, SurfaceFit, SurfacePlace, Tx, capture_color_info, el};

#[test]
fn media_feature_is_default_on_and_opt_out_drops_rune_media() {
    let rune_manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune/Cargo.toml");
    let render_manifest = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-render-core/Cargo.toml"
    ))
    .expect("read crates/rune-render-core/Cargo.toml");
    let render_fx_manifest = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-render-fx/Cargo.toml"
    ))
    .expect("read crates/rune-render-fx/Cargo.toml");

    let native_surface_line = rune_manifest
        .lines()
        .find(|line| line.trim_start().starts_with("native-surface = ["))
        .expect("crates/rune/Cargo.toml must define native-surface feature");
    assert_eq!(
        native_surface_line.trim(),
        r#"native-surface = ["full-runtime", "dep:rune-media-surface", "rune-render-core/media", "rune-render-fx?/media", "rune-el/media", "rune-runtime/media", "rune-runtime-paint/media", "rune-host/native-surface", "rune-devtools?/native-surface"]"#,
    );
    assert!(
        !native_surface_line.contains("rune-media-av"),
        "rune native-surface must not pull in rune-media-av: {native_surface_line}"
    );
    assert!(
        rune_manifest.contains(r#"media = ["native-surface", "dep:rune-media-av", "rune-host/media", "rune-devtools?/media"]"#),
        "rune media feature must imply native-surface and enable dep:rune-media-av, rune-host/media, and rune-devtools?/media"
    );
    for (name, rel) in [
        ("crates/rune-host/Cargo.toml", "/../rune-host/Cargo.toml"),
        ("crates/rune-devtools/Cargo.toml", "/../rune-devtools/Cargo.toml"),
    ] {
        let manifest = std::fs::read_to_string(format!("{}{rel}", env!("CARGO_MANIFEST_DIR")))
            .unwrap_or_else(|e| panic!("read {name}: {e}"));
        let start = manifest
            .find("native-surface = [")
            .unwrap_or_else(|| panic!("{name} must define native-surface feature"));
        let end = manifest[start..].find(']').expect("closing bracket") + start + 1;
        let block = &manifest[start..end];
        assert!(
            !block.contains("rune-media-av"),
            "{name} native-surface must not pull in rune-media-av: {block}"
        );
        assert!(
            !block.contains("web-surface"),
            "{name} native-surface must not pull in rune-media-surface/web-surface: {block}"
        );
    }
    let host_manifest = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-host/Cargo.toml"
    ))
    .expect("read crates/rune-host/Cargo.toml");
    assert!(
        host_manifest
            .contains(r#"web-surface = ["native-surface", "rune-media-surface?/web-surface"]"#),
        "rune-host web-surface must imply native-surface and forward rune-media-surface?/web-surface"
    );
    assert!(
        host_manifest.contains(
            r#"web-video = ["media", "web-surface", "rune-media-surface?/web-video", "rune-media-av?/web-video", "rune-runtime/web-video"]"#
        ),
        "rune-host web-video must imply media and web-surface"
    );
    let ms_manifest = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-media-surface/Cargo.toml"
    ))
    .expect("read crates/rune-media-surface/Cargo.toml");
    assert!(
        ms_manifest
            .lines()
            .any(|line| line.trim() == "web-surface = []"),
        "rune-media-surface web-surface must enable SurfaceRenderer without web-sys or rune-media-av"
    );
    assert!(
        ms_manifest.contains(
            r#"web-video = ["web-surface", "dep:js-sys", "dep:wasm-bindgen", "dep:web-sys"]"#
        ),
        "rune-media-surface web-video must imply web-surface"
    );

    let rune_default = rune_manifest
        .lines()
        .find(|line| line.trim_start().starts_with("default = ["))
        .expect("crates/rune/Cargo.toml must define default features");
    assert!(
        rune_default.contains(r#""media""#),
        "media must stay enabled by default in crates/rune/Cargo.toml: {rune_default}"
    );
    for pkg in ["rune-media-surface", "rune-media-av"] {
        assert!(
            !rune_default.contains(&format!(r#""{pkg}/default""#)),
            "crates/rune/Cargo.toml default must use weak {pkg}?/default once {pkg} is optional"
        );
        let dep = rune_manifest
            .lines()
            .find(|line| line.trim_start().starts_with(&format!("{pkg} = {{")))
            .unwrap_or_else(|| panic!("crates/rune/Cargo.toml must declare {pkg} dependency"));
        assert!(
            dep.contains("optional = true"),
            "{pkg} must be optional in crates/rune/Cargo.toml: {dep}"
        );
    }

    let rune_metal = rune_manifest
        .lines()
        .find(|line| line.trim_start().starts_with("metal-backend = ["))
        .expect("crates/rune/Cargo.toml must define metal-backend feature");
    for pkg in ["rune-media-surface", "rune-media-av"] {
        assert!(
            rune_metal.contains(&format!(r#""{pkg}?/metal-backend""#))
                && !rune_metal.contains(&format!(r#""{pkg}/metal-backend""#)),
            "rune metal-backend must use weak {pkg}?/metal-backend so --no-default-features --features metal-backend does not link {pkg}: {rune_metal}"
        );
    }

    let rune_dx12 = rune_manifest
        .lines()
        .find(|line| line.trim_start().starts_with("dx12-backend = ["))
        .expect("crates/rune/Cargo.toml must define dx12-backend feature");
    for pkg in ["rune-media-surface", "rune-media-av"] {
        assert!(
            rune_dx12.contains(&format!(r#""{pkg}?/dx12-backend""#))
                && !rune_dx12.contains(&format!(r#""{pkg}/dx12-backend""#)),
            "rune dx12-backend must use weak {pkg}?/dx12-backend so --no-default-features --features dx12-backend does not link {pkg}: {rune_dx12}"
        );
    }
    assert!(
        !rune_dx12.contains("uber-shaders") && !rune_dx12.contains("full-runtime"),
        "rune dx12-backend must not imply uber-shaders or full-runtime: {rune_dx12}"
    );
    let rune_direct_dx12 = rune_manifest
        .lines()
        .find(|line| line.trim_start().starts_with("direct-dx12 = ["))
        .expect("crates/rune/Cargo.toml must define direct-dx12 feature");
    assert!(
        rune_direct_dx12.contains(r#""dx12-backend""#),
        "rune direct-dx12 must imply dx12-backend: {rune_direct_dx12}"
    );

    assert!(
        rune_manifest.contains(r#"macos-media = ["media", "rune-media-av?/macos-media"]"#),
        "macos-media must imply media and use weak rune-media-av?/macos-media"
    );
    assert!(
        rune_manifest.contains(r#"web-audio = ["media", "rune-media-av?/web-audio"]"#),
        "web-audio must imply media and use weak rune-media-av?/web-audio without rune-media-surface/web-video"
    );
    assert!(
        rune_manifest.contains(r#"web-surface = ["native-surface", "rune-media-surface?/web-surface", "rune-host/web-surface"]"#),
        "web-surface must imply native-surface and forward rune-media-surface?/web-surface and rune-host/web-surface"
    );
    assert!(
        rune_manifest.contains(r#"web-video = ["web-audio", "web-surface", "media", "rune-media-surface?/web-video", "rune-media-av?/web-video", "rune-runtime/web-video", "rune-runtime-paint/web-video", "rune-host/web-video"]"#),
        "web-video must imply web-audio, web-surface, and media and use weak rune-media-surface?/web-video and rune-media-av?/web-video"
    );
    let media_av_manifest = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-media-av/Cargo.toml"
    ))
    .expect("read crates/rune-media-av/Cargo.toml");
    assert!(
        media_av_manifest
            .contains(r#"web-audio = ["dep:js-sys", "dep:wasm-bindgen", "dep:web-sys"]"#),
        "rune-media-av web-audio must not enable rune-media-surface/web-video"
    );
    assert!(
        media_av_manifest.contains(
            r#"web-video = ["web-audio", "rune-media-surface/web-video", "web-sys?/HtmlVideoElement"]"#
        ),
        "rune-media-av web-video must imply web-audio, rune-media-surface/web-video, and web-sys?/HtmlVideoElement"
    );
    assert!(
        rune_manifest.contains(r#"windows-media = ["media", "rune-media-av?/windows-media"]"#),
        "windows-media must imply media and use weak rune-media-av?/windows-media"
    );

    let runtime_manifest = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-runtime/Cargo.toml"
    ))
    .expect("read crates/rune-runtime/Cargo.toml");
    assert!(
        runtime_manifest.contains(r#"media = ["dep:rune-media-surface", "rune-render-core/media", "rune-el/media"]"#),
        "rune-runtime media feature must depend only on rune-media-surface"
    );
    assert!(
        !runtime_manifest
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .any(|line| line.contains("rune-media-av")),
        "crates/rune-runtime/Cargo.toml must never depend on rune-media-av"
    );
    assert!(
        rune_default.contains(r#""windows-media""#),
        "windows-media must stay enabled by default in crates/rune/Cargo.toml: {rune_default}"
    );

    assert!(
        render_manifest.lines().any(|line| line.trim() == "media = []"),
        "rune-render-core must define media = [] with zero rune-media dependency"
    );
    let render_default = render_manifest
        .lines()
        .find(|line| line.trim_start().starts_with("default = ["))
        .expect("crates/rune-render-core/Cargo.toml must define default features");
    assert!(
        render_default.contains(r#""media""#),
        "media must stay enabled by default in crates/rune-render-core/Cargo.toml: {render_default}"
    );
    assert!(
        !render_default.contains("rune-media"),
        "crates/rune-render-core/Cargo.toml default must not reference rune-media: {render_default}"
    );
    assert!(
        !render_manifest
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .any(|line| line.contains("rune-media")),
        "crates/rune-render-core/Cargo.toml must have zero non-comment rune-media references"
    );
    let render_metal = render_manifest
        .lines()
        .find(|line| line.trim_start().starts_with("metal-backend = ["))
        .expect("crates/rune-render-core/Cargo.toml must define metal-backend feature");
    assert!(
        !render_metal.contains("rune-media"),
        "rune-render-core metal-backend must not reference rune-media: {render_metal}"
    );
    assert!(
        !render_fx_manifest
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .any(|line| line.contains("rune-media")),
        "crates/rune-render-fx/Cargo.toml must have zero non-comment rune-media references"
    );
}

#[test]
fn non_media_surface_fit_color_info_and_size_invariants_hold() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<rune::El>(), 160, "El must remain 160 bytes");
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx must remain <= 400 bytes, got {}",
        std::mem::size_of::<Tx>()
    );

    let px = Pixels::new();
    let _styled = el()
        .size(64.0, 48.0)
        .pixels_fit(&px, SurfaceFit::Fill)
        .surface_anchor(Align::Start, Align::End)
        .surface_unscaled(true);

    let place = SurfacePlace::anchored(Align::Start, Align::Center);
    assert!(SurfaceFit::Fit.placement(place, [64.0, 48.0], (32, 16)).is_some());

    let info = capture_color_info(rune::wgpu::TextureFormat::Rgba8Unorm, true);
    assert_eq!(
        info,
        ColorInfo {
            matrix: Matrix::Bt709,
            transfer: Transfer::Srgb,
            gamut: ColorGamut::Srgb,
        }
    );

    #[cfg(feature = "native-surface")]
    {
        use rune::native_surface::{ByteFrame, Format, PlaneRecycler};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingRecycler(AtomicUsize);
        impl PlaneRecycler for CountingRecycler {
            fn recycle(&self, _planes: [Vec<u8>; 2]) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let surf = rune::NativeSurface::new();
        let recycler = Arc::new(CountingRecycler(AtomicUsize::new(0)));
        let frame = ByteFrame::new(2, 2, Format::Bgra, info, [vec![0_u8; 16], Vec::new()]);
        surf.push_bytes_with_recycler(frame, 1, Arc::clone(&recycler) as Arc<dyn PlaneRecycler>)
            .expect("push recyclable frame");
        let _video_el = el().size(64.0, 48.0).native_surface(&surf, SurfaceFit::Fit);
        surf.clear();
        assert_eq!(recycler.0.load(Ordering::Relaxed), 1);
    }
}

#[cfg(feature = "media")]
#[test]
fn media_feature_reexports_timeline_audio_clock_frame_thumbnail_and_voice_helpers() {
    use rune::native_surface::{ByteFrame, Format};
    use rune::{
        AudioTrackId, CallbackPcmSource, FakeVoice, FrameBudget, FrameClock, FrameIndex, FrameKey,
        FrameRate, FrameRingCache, GopDecoderFactory, GopDecoderSession, MixerConfig, MotionEvent,
        MultiTrackMixer, PcmWindowSource, RationalTime, ShuttleConfig, ShuttleEvent, ShuttleRate,
        ShuttleState,
        ShuttleTransport, ThumbnailAssetId, ThumbnailCacheBudget, ThumbnailPoolConfig,
        ThumbnailStripCache, ThumbnailStripError, ThumbnailStripPool, TrackConfig, TrackId,
        TrackRole, VideoFrame, Voice, VoiceSpec, VoiceState, WaveformBuilder, WaveformConfig,
        WaveformMipmap, step_shuttle,
    };
    use std::any::TypeId;
    use std::sync::Arc;

    // Waveform mipmap (synchronous + background builder)
    let samples = vec![0.25_f32; 512];
    let sync_mip = WaveformMipmap::from_pcm_f32(48_000, 1, &samples, WaveformConfig::new())
        .expect("build sync waveform mipmap");
    assert_eq!(sync_mip.sample_rate(), 48_000);
    assert_eq!(sync_mip.total_frames(), 512);
    assert!(sync_mip.level_count() >= 1);

    let pcm_source: Arc<dyn PcmWindowSource> = Arc::new(
        CallbackPcmSource::new(48_000, 1, 512, |_start, dst| {
            dst.fill(0.25);
            Ok(dst.len())
        })
        .expect("create callback PCM source"),
    );
    let async_mip = WaveformBuilder::new(Arc::clone(&pcm_source))
        .config(WaveformConfig::new())
        .start()
        .expect("start waveform builder job")
        .wait()
        .expect("wait for waveform mipmap");
    assert_eq!(async_mip.total_frames(), sync_mip.total_frames());
    assert_eq!(async_mip.level_count(), sync_mip.level_count());

    // Multi-track mixer + AudioTrackId alias vs rune::media::audio::TrackId
    let mixer_cfg = MixerConfig::new(48_000, 1).expect("create mixer config");
    let mut mixer = MultiTrackMixer::new(mixer_cfg).expect("create multi-track mixer");
    let track_handle = mixer
        .add_track(pcm_source, TrackConfig::new(TrackRole::Dialogue))
        .expect("add dialogue track");
    let audio_track_id: AudioTrackId = track_handle.id();
    let media_track_id: rune::media::audio::TrackId = audio_track_id;
    let media_root_track_id: rune::media::TrackId = media_track_id;
    assert_eq!(media_root_track_id.get(), audio_track_id.get());

    let mut mix_out = [0.0_f32; 64];
    let mixed_frames = mixer.mix_block(0, &mut mix_out).expect("mix audio block");
    assert_eq!(mixed_frames, 64);
    assert!(mix_out[0] > 0.1, "expected audible mixed sample, got {}", mix_out[0]);

    // Shuttle transport + step_shuttle
    let shuttle_cfg = ShuttleConfig::stereo_48k(48_000).frame_rate(FrameRate::FPS_24);
    let mut transport = ShuttleTransport::new(shuttle_cfg);
    let fwd_effects = transport.handle_event(ShuttleEvent::PressL);
    assert!(!fwd_effects.is_empty());
    assert_eq!(transport.rate(), ShuttleRate::Fwd1x);

    let mut shuttle_state = ShuttleState::Paused { position_frames: 1024.0 };
    let effects = step_shuttle(&mut shuttle_state, ShuttleEvent::PressJ, &shuttle_cfg);
    assert_eq!(shuttle_state.rate(), ShuttleRate::Rev1x);
    assert!(!effects.is_empty());

    // Rational frame clock
    let mut clock = FrameClock::stepped(FrameRate::FPS_24);
    let receipt = clock.step_next().expect("step frame clock");
    assert_eq!(clock.current_frame(), FrameIndex::new(1));
    assert_eq!(receipt.frame(), FrameIndex::new(1));
    assert_eq!(
        receipt.presentation_time(),
        RationalTime::new(1, 24).expect("1/24 rational timestamp")
    );

    // Decoded frame ring cache
    let ring = FrameRingCache::new(FrameBudget::new(4, 1024 * 1024));
    let color = ColorInfo {
        matrix: Matrix::Bt709,
        transfer: Transfer::Srgb,
        gamut: ColorGamut::Srgb,
    };
    let bytes = ByteFrame::new(2, 2, Format::Bgra, color, [vec![0_u8; 16], Vec::new()]);
    let video_frame = VideoFrame::from_bytes(bytes, 1).expect("build CPU video frame");
    let frame_key = FrameKey::from_raw(1, 0);
    let insert_outcome = ring.insert(frame_key, video_frame);
    assert!(matches!(
        insert_outcome,
        rune::media::frame::InsertOutcome::Cached { .. }
    ));
    assert!(ring.contains(frame_key));
    assert!(ring.get(frame_key).is_some());

    // Thumbnail strip cache & pool
    let strip_cache = ThumbnailStripCache::new(ThumbnailCacheBudget::new(16, 1024 * 1024));
    let factory: Arc<dyn GopDecoderFactory> = Arc::new(
        |_asset: ThumbnailAssetId| -> Result<Box<dyn GopDecoderSession>, ThumbnailStripError> {
            Err(ThumbnailStripError::DecoderOpenFailed("stub decoder".into()))
        },
    );
    let pool = ThumbnailStripPool::with_cache(
        ThumbnailPoolConfig::new().with_max_workers(1),
        strip_cache,
        factory,
    );
    assert_eq!(pool.cache().stats().resident_entries, 0);
    assert_eq!(pool.global_generation(), 0);
    assert_eq!(pool.advance_global_generation(), 1);

    // Voice helpers via FakeVoice
    let fake_voice = FakeVoice::new();
    let (voice, _mic, _speaker) =
        Voice::open_fake(VoiceSpec::new(48_000, 1), &fake_voice).expect("open fake voice");
    assert_eq!(voice.sample_rate(), 48_000);
    assert_eq!(voice.channels(), 1);
    assert_eq!(voice.state(), VoiceState::Stopped);
    drop(voice);

    // Full rune::media module re-export (audio, grade, remote)
    let grade_chain = rune::media::grade::GradeChain::new();
    assert!(grade_chain.is_identity());

    let mut chunk_cache = rune::media::remote::ChunkCache::new(
        rune::media::remote::ChunkCacheConfig::default(),
        "rune-media-reexport-test",
    )
    .expect("create remote chunk cache");
    assert!(!chunk_cache.has_cached_chunks());
    let chunk_outcome = chunk_cache.insert(0, Arc::<[u8]>::from([1_u8, 2, 3, 4].as_slice()));
    assert_eq!(chunk_outcome, rune::media::remote::ChunkInsertOutcome::Inserted);
    assert!(chunk_cache.contains(0));

    // Confirm rune::TrackId still resolves unambiguously to rune_motion::TrackId
    fn settled_motion_track(event: MotionEvent) -> Option<TrackId> {
        match event {
            MotionEvent::Settled { track, .. } => Some(track),
            MotionEvent::Completed { .. } => None,
        }
    }
    let _motion_track_fn: fn(MotionEvent) -> Option<TrackId> = settled_motion_track;
    assert_ne!(TypeId::of::<TrackId>(), TypeId::of::<AudioTrackId>());
    assert_eq!(TypeId::of::<AudioTrackId>(), TypeId::of::<rune::media::TrackId>());
    assert_eq!(TypeId::of::<AudioTrackId>(), TypeId::of::<rune::media::audio::TrackId>());
}

#[test]
fn apple_gpu_backend_features_stay_default_on_and_docs_match_contract() {
    let rune_manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune/Cargo.toml");
    let gpu_manifest = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-gpu/Cargo.toml"
    ))
    .expect("read crates/rune-gpu/Cargo.toml");

    for (name, manifest) in [
        ("crates/rune/Cargo.toml", &rune_manifest),
        ("crates/rune-gpu/Cargo.toml", &gpu_manifest),
    ] {
        let default_line = manifest
            .lines()
            .find(|line| line.trim_start().starts_with("default = ["))
            .unwrap_or_else(|| panic!("{name} must define default features"));
        assert!(
            default_line.contains(r#""metal-backend""#),
            "metal-backend must stay enabled in default in {name}: {default_line}"
        );
        assert!(
            default_line.contains(r#""dx12-backend""#),
            "dx12-backend must stay enabled in default in {name}: {default_line}"
        );
        assert!(
            !default_line.contains(r#""wgpu-metal-fallback""#),
            "retired no-op wgpu-metal-fallback must stay out of default in {name}: {default_line}"
        );
        assert!(
            !manifest.contains("default-features = false` draws with wgpu")
                && !manifest.contains("default-features = false draws with wgpu"),
            "{name} must not contain stale 'default-features = false draws with wgpu' wording"
        );
    }

    if let Ok(pages) = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../site/src/pages.tsx"
    )) {
        assert!(
            !pages.contains("default-features = false</code> draws with wgpu")
                && !pages.contains("default-features = false draws with wgpu"),
            "site/src/pages.tsx must not contain stale 'default-features = false draws with wgpu' wording"
        );
    }
}
