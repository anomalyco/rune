use super::ahb::{
    AHB_READER_MAX_IMAGES, AIMAGE_FORMAT_PRIVATE, AhbDeliveryState, AhbPolicyInput,
    AndroidVideoPath, CpuFallbackReason, force_cpu_from_env_values, format_crop_from_jni,
    parse_env_bool, resolve_ahb_crop, select_video_path, should_defer_video_open,
};
use super::super::phases::{Event, Stage, step};
use super::super::{Control, Kind};
use crate::frame::CropRect;

fn base_input() -> AhbPolicyInput {
    AhbPolicyInput {
        video_enabled: true,
        force_cpu: false,
        downgraded: false,
        cpu_renderer: false,
        can_import_external_ycbcr: Some(true),
    }
}

#[test]
fn ahb_constants_match_ndk_and_pool_headroom() {
    assert_eq!(AIMAGE_FORMAT_PRIVATE, 0x22);
    assert!((4..=8).contains(&AHB_READER_MAX_IMAGES));
}

#[test]
fn select_video_path_precedence() {
    assert_eq!(select_video_path(base_input()), AndroidVideoPath::HardwareBuffer);
    assert!(select_video_path(base_input()).prefers_hardware_buffer());

    let audio = AhbPolicyInput { video_enabled: false, ..base_input() };
    assert_eq!(select_video_path(audio), AndroidVideoPath::CpuYuv(CpuFallbackReason::AudioOnly));

    let env = AhbPolicyInput { force_cpu: true, ..base_input() };
    assert_eq!(select_video_path(env), AndroidVideoPath::CpuYuv(CpuFallbackReason::EnvOverride));

    let downgraded = AhbPolicyInput { downgraded: true, ..base_input() };
    assert_eq!(
        select_video_path(downgraded),
        AndroidVideoPath::CpuYuv(CpuFallbackReason::Downgraded)
    );

    let cpu_renderer = AhbPolicyInput { cpu_renderer: true, ..base_input() };
    assert_eq!(
        select_video_path(cpu_renderer),
        AndroidVideoPath::CpuYuv(CpuFallbackReason::CpuRenderer)
    );

    let no_ycbcr = AhbPolicyInput { can_import_external_ycbcr: Some(false), ..base_input() };
    assert_eq!(
        select_video_path(no_ycbcr),
        AndroidVideoPath::CpuYuv(CpuFallbackReason::UnsupportedVulkan)
    );

    let unknown = AhbPolicyInput { can_import_external_ycbcr: None, ..base_input() };
    assert_eq!(
        select_video_path(unknown),
        AndroidVideoPath::CpuYuv(CpuFallbackReason::DeviceNotReady)
    );
}

#[test]
fn defer_video_open_waits_only_until_pull_or_known_caps() {
    let unknown = AhbPolicyInput { can_import_external_ycbcr: None, ..base_input() };
    assert!(should_defer_video_open(unknown, false, false, false));
    // First pull opens immediately (CPU-safe if note_device still has not run).
    assert!(!should_defer_video_open(unknown, false, false, true));
    // Existing session or failed player never defers.
    assert!(!should_defer_video_open(unknown, true, false, false));
    assert!(!should_defer_video_open(unknown, false, true, false));
    // Audio, forced CPU, downgraded, CPU renderer, and known Vulkan caps never defer.
    assert!(!should_defer_video_open(
        AhbPolicyInput { video_enabled: false, ..unknown },
        false,
        false,
        false,
    ));
    assert!(!should_defer_video_open(
        AhbPolicyInput { force_cpu: true, ..unknown },
        false,
        false,
        false,
    ));
    assert!(!should_defer_video_open(
        AhbPolicyInput { cpu_renderer: true, ..unknown },
        false,
        false,
        false,
    ));
    assert!(!should_defer_video_open(base_input(), false, false, false));
}

#[test]
fn delivery_state_tracks_first_push_cpu_fallback_and_latched_downgrade() {
    let mut state = AhbDeliveryState::default();
    assert!(!state.is_ahb());
    assert!(!state.should_downgrade_on_surface_error(true));

    state = state.on_session_opened(AndroidVideoPath::HardwareBuffer);
    assert_eq!(state, AhbDeliveryState::Ahb { pushed_any: false });
    // Stale surface error before pushing an AHB frame must not trigger a downgrade.
    assert!(!state.should_downgrade_on_surface_error(true));

    assert!(state.note_ahb_pushed());
    assert!(!state.note_ahb_pushed());
    assert_eq!(state, AhbDeliveryState::Ahb { pushed_any: true });
    assert!(!state.should_downgrade_on_surface_error(false));
    assert!(state.should_downgrade_on_surface_error(true));

    // Silent fallback to CPU (e.g. HLS handoff or missing libmediandk.so).
    let mut hls = AhbDeliveryState::Ahb { pushed_any: false };
    assert!(hls.note_cpu_frame());
    assert!(!hls.note_cpu_frame());
    assert_eq!(hls, AhbDeliveryState::Cpu);

    // Downgrade is one-way for the lifetime of the player.
    let downgraded = AhbDeliveryState::Downgraded;
    assert!(downgraded.is_downgraded());
    assert_eq!(
        downgraded.on_session_opened(AndroidVideoPath::HardwareBuffer),
        AhbDeliveryState::Downgraded
    );
}

#[test]
fn resolve_ahb_crop_handles_exclusive_aimage_and_inclusive_media_format() {
    let coded = [1920, 1088];
    // Full-frame AImage crop yields None; falls back to tighter inclusive MediaFormat crop.
    assert_eq!(resolve_ahb_crop(coded, Some([0, 0, 1920, 1088]), None), None);
    assert_eq!(
        resolve_ahb_crop(coded, Some([0, 0, 1920, 1088]), Some([0, 0, 1919, 1079])),
        Some(CropRect::new(0, 0, 1920, 1080))
    );
    // Non-full exclusive AImage crop wins over MediaFormat crop.
    assert_eq!(
        resolve_ahb_crop(coded, Some([8, 4, 1912, 1084]), Some([0, 0, 1919, 1079])),
        Some(CropRect::new(8, 4, 1904, 1080))
    );
    // Full-frame inclusive MediaFormat crop yields None.
    assert_eq!(resolve_ahb_crop(coded, None, Some([0, 0, 1919, 1087])), None);
    // Out-of-bounds, inverted, negative, and i32::MAX crops are safely ignored without overflow.
    assert_eq!(resolve_ahb_crop(coded, Some([0, 0, 1921, 1080]), None), None);
    assert_eq!(resolve_ahb_crop(coded, Some([-1, 0, 1920, 1080]), None), None);
    assert_eq!(resolve_ahb_crop(coded, Some([100, 0, 100, 1080]), None), None);
    assert_eq!(resolve_ahb_crop(coded, None, Some([0, 0, i32::MAX, i32::MAX])), None);
    assert_eq!(resolve_ahb_crop([0, 1080], Some([0, 0, 10, 10]), None), None);

    // Invalid AImage crop falls through to valid MediaFormat crop.
    assert_eq!(
        resolve_ahb_crop(coded, Some([0, 0, 0, 0]), format_crop_from_jni(0, 0, 1919, 1079)),
        Some(CropRect::new(0, 0, 1920, 1080))
    );
    assert_eq!(format_crop_from_jni(-1, 0, 10, 10), None);
    assert_eq!(format_crop_from_jni(10, 0, 9, 10), None);
}

#[test]
fn env_override_parsing() {
    for truthy in ["1", "true", "TRUE", " on ", "Yes"] {
        assert!(parse_env_bool(Some(truthy)), "{truthy}");
    }
    for falsy in ["", "0", "false", "off", "no", "2"] {
        assert!(!parse_env_bool(Some(falsy)), "{falsy}");
    }
    assert!(!parse_env_bool(None));
    assert!(force_cpu_from_env_values(Some("1"), None));
    assert!(force_cpu_from_env_values(None, Some("software")));
    assert!(force_cpu_from_env_values(None, Some(" CPU ")));
    assert!(!force_cpu_from_env_values(Some("0"), Some("hardware")));
}

#[test]
fn release_then_player_made_preserves_position_for_cpu_downgrade() {
    let mut ctl = Control { kind: Kind::Video, ..Control::default() };
    let now = rune_core::time::now();
    let _ = step(&mut ctl, Event::PlayerMade { created: now });
    let _ = step(&mut ctl, Event::Play);
    ctl.time = 12.5;
    let _ = step(&mut ctl, Event::Release);
    assert!(matches!(ctl.stage, Stage::Bare));
    assert!(ctl.playing());
    let _ = step(&mut ctl, Event::PlayerMade { created: now });
    assert!(ctl.pending.is_some(), "reopened CPU session must seek back to prior position");
    assert!(ctl.playing());
}
