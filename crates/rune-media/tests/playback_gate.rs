#![cfg(not(target_arch = "wasm32"))]

use rune_media::Player;

fn run_child(test_name: &str) {
    let exe = std::env::current_exe().expect("test binary path");
    let out = std::process::Command::new(exe)
        .args(["--exact", test_name, "--ignored", "--nocapture"])
        .output()
        .expect("spawn isolated playback-gate probe");
    assert!(
        out.status.success(),
        "isolated playback-gate check `{test_name}` failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

#[test]
#[ignore = "invoked in a fresh child process by enable_playback_before_player_without_surface"]
fn enable_playback_before_player_without_surface_child() {
    assert!(!rune_media::video::playback_enabled(), "fresh process must start headless");

    rune_media::video::enable_playback();
    assert!(
        rune_media::video::playback_enabled(),
        "enable_playback must activate the live gate before any Player or surface exists",
    );

    let clip = Player::url("https://example.com/deferred.mp4");
    clip.play();
    assert!(rune_media::video::playback_enabled());
    #[cfg(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "windows", feature = "windows-media"),
        target_os = "linux",
    ))]
    assert!(
        clip.is_playing(),
        "video clip started after enable_playback without a surface must stay in playing intent",
    );

    // Repeating enable_playback after Player creation must be an idempotent no-op.
    rune_media::video::enable_playback();
    assert!(rune_media::video::playback_enabled());
}

#[test]
fn enable_playback_before_player_without_surface() {
    run_child("enable_playback_before_player_without_surface_child");
}

#[test]
#[ignore = "invoked in a fresh child process by player_created_and_played_before_enable_playback"]
fn player_created_and_played_before_enable_playback_child() {
    assert!(!rune_media::video::playback_enabled(), "fresh process must start headless");

    let video = Player::url("https://example.com/pre-enable.mp4");
    let audio = Player::audio("https://example.com/pre-enable.m4a");
    video.play();
    audio.play();
    assert!(
        !rune_media::video::playback_enabled(),
        "creating and playing players alone must not enable windowed playback",
    );

    rune_media::video::enable_playback();
    assert!(
        rune_media::video::playback_enabled(),
        "enable_playback must flip live playback on for pre-existing players",
    );
    #[cfg(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "windows", feature = "windows-media"),
        target_os = "linux",
    ))]
    {
        assert!(video.is_playing());
        assert!(audio.is_playing());
    }

    // Calling enable_playback again after activation must stay idempotent.
    rune_media::video::enable_playback();
    assert!(rune_media::video::playback_enabled());

    let late = Player::url("https://example.com/post-enable.mp4");
    late.play();
    assert!(rune_media::video::playback_enabled());
    drop((video, audio, late));
}

#[test]
fn player_created_and_played_before_enable_playback() {
    run_child("player_created_and_played_before_enable_playback_child");
}
