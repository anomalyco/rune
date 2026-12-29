use super::super::cue::{
    SubtitleAlign, SubtitleBorderStyle, SubtitleFade, SubtitleMargins, SubtitlePosition,
};
use super::super::TextTrackSlot;
use super::{AssError, has_ass_header, parse_ass, parse_ass_with_limits};
use crate::lock::lock;
use crate::native_surface::NativeSurface;
use crate::video::{BACKEND, Control, Kind, MediaSource, Player, Shared, WakerSlot, backend};
use rune_core::Color;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

fn bare_player(kind: Kind) -> Player {
    let shared = Arc::new(Shared {
        source: MediaSource::from("clip.mp4"),
        headers: Vec::new(),
        audio: None,
        kind,
        video_only: false,
        ctl: Mutex::new(Control { muted: kind == Kind::Video, kind, ..Control::default() }),
        wakes: Mutex::new(Vec::new()),
        waker: WakerSlot::default(),
        notified: AtomicU64::new(0),
        native: Mutex::new(backend::Native::default()),
        text_tracks: TextTrackSlot::default(),
        grade: Default::default(),
        backend: &BACKEND,
    });
    Player { surface: NativeSurface::with_video_source(shared.clone()), shared }
}

fn attach_counter(player: &Player) -> Arc<AtomicUsize> {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    player.set_waker(Arc::new(move || {
        seen.fetch_add(1, Ordering::Relaxed);
    }));
    calls
}

#[test]
fn header_validation_and_empty_scripts() {
    assert!(has_ass_header("[Script Info]\n"));
    assert!(has_ass_header("\u{FEFF}\r\n; comment\r\n[script info]\r\n"));
    assert!(has_ass_header("[V4+ Styles]\n"));
    assert!(has_ass_header("[V4 Styles]\n"));
    assert!(has_ass_header("[Events]\n"));
    assert!(!has_ass_header(""));
    assert!(!has_ass_header("; only a comment\n"));
    assert!(!has_ass_header("WEBVTT\n\n00:00.000 --> 00:01.000\nHi\n"));
    assert!(!has_ass_header("1\n00:00:01,000 --> 00:00:02,000\nSRT\n"));
    assert!(!has_ass_header("[Fonts]\nfontname: foo\n"));
    assert!(!has_ass_header("plain text"));

    assert_eq!(parse_ass("not ass"), Err(AssError::MissingHeader));
    let empty = parse_ass("\u{FEFF}[Script Info]\nTitle: Empty\n\n[Events]\n").unwrap();
    assert!(empty.is_empty());
    assert_eq!(empty.next_boundary_after(0.0), None);
}

#[test]
fn parses_script_info_styles_margins_and_colors() {
    let script = "\u{FEFF}[Script Info]\r\n\
; generated\r\n\
PlayResX: 1920\r\n\
PlayResY: 1080\r\n\
\r\n\
[V4+ Styles]\r\n\
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\r\n\
Style: Default,Noto Sans,48,&H00112233,&H0000FFFF,&H800000FF,&HFF000000,-1,0,-1,1,110,95,1.5,-12,3,3.5,2.5,2,20,30,40,1\r\n\
\r\n\
[Fonts]\r\n\
fontname: ignored.ttf\r\n\
\r\n\
[Events]\r\n\
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\r\n\
Comment: 0,0:00:01.00,0:00:03.00,Default,Note,0,0,0,,Hidden comment\r\n\
Dialogue: 0,0:00:01.25,0:00:03.50,*Default,Alice,0,50,0,,Hello, world, with commas!\r\n";

    let table = parse_ass(script).unwrap();
    assert_eq!(table.len(), 1);
    let cues = table.active_styled_at(2.0);
    assert_eq!(cues.len(), 1);
    let cue = &cues[0];
    assert_eq!(cue.play_res, Some((1920, 1080)));
    assert_eq!(cue.start, 1.25);
    assert_eq!(cue.end, 3.5);
    assert_eq!(cue.style_name, "Default");
    assert_eq!(cue.actor, "Alice");
    assert_eq!(cue.margins, SubtitleMargins { left: 20, right: 50, vertical: 40 });
    assert_eq!(cue.alignment, SubtitleAlign::BottomCenter);
    assert_eq!(cue.text, "Hello, world, with commas!");
    assert_eq!(cue.style.font_name, "Noto Sans");
    assert_eq!(cue.style.font_size, Some(48.0));
    // ASS &HAABBGGRR -> sRGBA with inverted alpha.
    assert_eq!(cue.style.primary_color, Color::srgba_u8(0x33, 0x22, 0x11, 255));
    assert_eq!(cue.style.secondary_color, Color::srgba_u8(0xFF, 0xFF, 0x00, 255));
    assert_eq!(cue.style.outline_color, Color::srgba_u8(0xFF, 0x00, 0x00, 255 - 0x80));
    assert_eq!(cue.style.back_color, Color::srgba_u8(0, 0, 0, 0));
    assert!(cue.style.bold);
    assert!(!cue.style.italic);
    assert!(cue.style.underline);
    assert!(cue.style.strikeout);
    assert_eq!(cue.style.scale_x, 110.0);
    assert_eq!(cue.style.scale_y, 95.0);
    assert_eq!(cue.style.spacing, 1.5);
    assert_eq!(cue.style.angle, -12.0);
    assert_eq!(cue.style.border_style, SubtitleBorderStyle::OpaqueBox);
    assert_eq!(cue.style.outline, 3.5);
    assert_eq!(cue.style.shadow, 2.5);

    // Single-axis and default PlayRes fallbacks.
    let res_1280 = parse_ass(
        "[Script Info]\nPlayResX: 1280\n[Events]\nDialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,A\n",
    )
    .unwrap();
    assert_eq!(res_1280.active_styled_at(0.0)[0].play_res, Some((1280, 1024)));

    let res_default =
        parse_ass("[Events]\nDialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,A\n").unwrap();
    assert_eq!(res_default.active_styled_at(0.0)[0].play_res, Some((384, 288)));
}

#[test]
fn parses_legacy_ssa_v4_styles_and_alignment() {
    let ssa = "[Script Info]\n\
ScriptType: v4.00\n\
[V4 Styles]\n\
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, TertiaryColour, BackColour, Bold, Italic, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, AlphaLevel, Encoding\n\
Style: Top,Arial,24,255,65535,0,0,0,-1,1,2,1,6,10,10,10,0,0\n\
[Events]\n\
Format: Marked, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: Marked=0,0:00:00.00,0:00:02.00,Top,,0,0,0,,Top line\n\
Dialogue: Marked=0,0:00:00.00,0:00:02.00,Top,,0,0,0,,{\\a10}Middle line\n";

    let cues = parse_ass(ssa).unwrap().active_styled_at(1.0);
    assert_eq!(cues.len(), 2);
    assert_eq!(cues[0].layer, 0);
    assert_eq!(cues[0].alignment, SubtitleAlign::TopCenter);
    assert_eq!(cues[0].style.primary_color, Color::srgba_u8(255, 0, 0, 255));
    assert!(cues[0].style.italic);
    assert_eq!(cues[1].alignment, SubtitleAlign::MiddleCenter);
}

#[test]
fn parses_inline_overrides_position_move_fade_and_karaoke() {
    let script = "[Script Info]\n\
PlayResX: 1280\n\
PlayResY: 720\n\
WrapStyle: 0\n\
[V4+ Styles]\n\
Format: Name, Fontname, Fontsize, PrimaryColour, OutlineColour, Bold, Alignment\n\
Style: Default,Arial,32,&H00FFFFFF,&H00000000,0,2\n\
Style: Alt,Serif,40,&H0000FF00,&H00000000,-1,2\n\
[Events]\n\
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: 0,0:00:00.00,0:00:04.00,Default,,0,0,0,,{note}{\\an8\\an2\\pos(640,80)\\move(0,0,10,10)\\fad(500,1000)}Hi {\\b700\\i1\\fs44\\fnMono\\c&H0000FF&\\1a&H40&\\3c&HFF0000&\\bord4\\shad1.5\\blur2}red{\\rAlt}alt{\\r}\\Nline\\ntwo\\h! {unclosed\n\
Dialogue: 0,0:00:05.00,0:00:09.00,Default,,0,0,0,,{\\move(100,200,300,400,1000,3000)\\q2}a\\nb\n\
Dialogue: 0,0:00:10.00,0:00:12.00,Default,,0,0,0,,{\\k25}Ka{\\kf50}ra{\\ko10}o{\\K15}ke\n";

    let table = parse_ass(script).unwrap();

    let c0 = &table.active_styled_at(1.0)[0];
    assert_eq!(c0.alignment, SubtitleAlign::TopCenter);
    assert_eq!(c0.position, Some(SubtitlePosition::Static { x: 640.0, y: 80.0 }));
    assert_eq!(c0.fade, Some(SubtitleFade { in_ms: 500, out_ms: 1000 }));
    let fade = c0.fade.unwrap();
    assert!((fade.opacity_at(0.25, 4.0) - 0.5).abs() < 1e-5);
    assert!((fade.opacity_at(2.0, 4.0) - 1.0).abs() < 1e-5);
    assert!((fade.opacity_at(3.5, 4.0) - 0.5).abs() < 1e-5);
    assert_eq!(c0.text, "Hi redalt\nline two\u{00A0}! {unclosed");
    assert_eq!(c0.runs.len(), 4);
    assert_eq!(c0.runs[0].text, "Hi ");
    assert_eq!(c0.runs[1].text, "red");
    assert!(c0.runs[1].style.bold);
    assert_eq!(c0.runs[1].style.font_weight, Some(700));
    assert!(c0.runs[1].style.italic);
    assert_eq!(c0.runs[1].style.font_size, Some(44.0));
    assert_eq!(c0.runs[1].style.font_name, "Mono");
    assert_eq!(c0.runs[1].style.primary_color, Color::srgba_u8(255, 0, 0, 255 - 0x40));
    assert_eq!(c0.runs[1].style.outline_color, Color::srgba_u8(0, 0, 255, 255));
    assert_eq!(c0.runs[1].style.outline, 4.0);
    assert_eq!(c0.runs[1].style.shadow, 1.5);
    assert_eq!(c0.runs[1].style.blur, 2.0);
    assert_eq!(c0.runs[2].text, "alt");
    assert_eq!(c0.runs[2].style.font_name, "Serif");
    assert_eq!(c0.runs[2].style.primary_color, Color::srgba_u8(0, 255, 0, 255));
    assert_eq!(c0.runs[3].style.font_name, "Arial");
    assert!(!c0.runs[3].style.bold);

    let c1 = &table.active_styled_at(6.0)[0];
    assert_eq!(c1.text, "a\nb");
    let pos = c1.position.unwrap();
    assert_eq!(pos.at(0.5, 4.0), (100.0, 200.0));
    assert_eq!(pos.at(2.0, 4.0), (200.0, 300.0));
    assert_eq!(pos.at(3.5, 4.0), (300.0, 400.0));

    let c2 = &table.active_styled_at(10.5)[0];
    assert_eq!(c2.text, "Karaoke");
    let durations: Vec<_> = c2.runs.iter().map(|r| (r.text.as_str(), r.karaoke_ms)).collect();
    assert_eq!(
        durations,
        vec![("Ka", Some(250)), ("ra", Some(500)), ("o", Some(100)), ("ke", Some(150))]
    );
}

#[test]
fn suppresses_vector_drawing_and_ignores_unsupported_tags() {
    let script = "[Events]\n\
Dialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,{\\p1}m 0 0 l 100 0 100 100 0 100{\\p0}\n\
Dialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,{\\t(0,500,\\fs99\\c&H0000FF&)\\clip(0,0,10,10)\\iclip(1,1,2,2)\\fade(255,0,255,0,100,200,300)\\frx45\\fry30\\pbo5\\xbord9}Keep{\\p1}m 0 0 l 5 5{\\p0} me\n";

    let table = parse_ass(script).unwrap();
    assert_eq!(table.len(), 1);
    let cue = &table.active_styled_at(1.0)[0];
    assert_eq!(cue.text, "Keep me");
    assert_eq!(cue.fade, None);
    assert_eq!(cue.runs.len(), 1);
    assert_eq!(cue.runs[0].style.font_size, Some(20.0));
    assert_eq!(cue.runs[0].style.primary_color, Color::srgba_u8(255, 255, 255, 255));
    assert_eq!(cue.runs[0].style.angle, 0.0);
    assert!(!cue.runs[0].style.italic);
}

#[test]
fn timing_boundaries_layer_order_and_limits() {
    let script = "[Events]\n\
Dialogue: 2,0:00:01.00,0:00:05.00,Default,,0,0,0,,Top layer\n\
Dialogue: 0,0:00:01.00,0:00:05.00,Default,,0,0,0,,Base first\n\
Dialogue: 0,0:00:02.00,0:00:04.00,Default,,0,0,0,,Base second\n\
Dialogue: 1,0:00:00.50,0:00:03.00,Default,,0,0,0,,Mid layer\n\
Dialogue: 0,0:00:05.00,0:00:05.00,Default,,0,0,0,,Zero length\n\
Dialogue: 0,0:99:00.00,0:99:01.00,Default,,0,0,0,,Bad minute\n";

    let table = parse_ass(script).unwrap();
    assert_eq!(table.len(), 4);
    assert_eq!(
        table.active_texts_at(2.5),
        vec!["Base first", "Base second", "Mid layer", "Top layer"]
    );
    // Half-open [start, end): Mid layer ends at 3.0.
    assert_eq!(table.active_texts_at(3.0), vec!["Base first", "Base second", "Top layer"]);
    assert_eq!(table.next_boundary_after(0.0), Some(0.5));
    assert_eq!(table.next_boundary_after(0.5), Some(1.0));
    assert_eq!(table.next_boundary_after(2.5), Some(3.0));
    assert_eq!(table.next_boundary_after(5.0), None);

    assert_eq!(parse_ass_with_limits(script, 4, 10, 10), Err(AssError::InputTooLarge));
    assert_eq!(parse_ass_with_limits(script, 4096, 10, 2), Err(AssError::TooManyCues));
    let many_styles = "[V4+ Styles]\nStyle: A,Arial,20\nStyle: B,Arial,20\n";
    assert_eq!(parse_ass_with_limits(many_styles, 4096, 1, 10), Err(AssError::TooManyStyles));
}

#[test]
fn player_ass_lifecycle_and_style_only_wake() {
    let player = bare_player(Kind::Video);
    let wakes = attach_counter(&player);
    let ass = "[Events]\n\
Dialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,{\\c&H0000FF&}Same\n\
Dialogue: 0,0:00:02.00,0:00:04.00,Default,,0,0,0,,{\\c&H00FF00&}Same\n";

    let id = player.add_text_track_ass(ass, "en", Some("English")).unwrap();
    assert_eq!(player.active_text_track(), Some(id));
    assert_eq!(player.active_text_cue().as_deref(), Some("Same"));
    assert_eq!(
        player.active_styled_cues()[0].runs[0].style.primary_color,
        Color::srgba_u8(255, 0, 0, 255)
    );

    // Advance into the second cue: identical plain text, different color.
    let before = wakes.load(Ordering::Relaxed);
    lock(&player.shared.ctl).time = 2.5;
    // Read-only getter reflects the new cue without swallowing the transition.
    assert_eq!(
        player.active_styled_cues()[0].runs[0].style.primary_color,
        Color::srgba_u8(0, 255, 0, 255)
    );
    assert!(player.shared.sync_text_tracks());
    player.shared.settle(false);
    assert!(wakes.load(Ordering::Relaxed) > before);
    assert!(!player.shared.sync_text_tracks());

    // Invalid replacement leaves the existing track intact.
    assert!(!player.replace_text_track_ass(id, "not-ass", "en", None));
    assert_eq!(player.active_text_cue().as_deref(), Some("Same"));

    // Replace ASS with WebVTT and verify active_styled_cues wraps it as a plain cue.
    let vtt = "WEBVTT\n\n00:00.000 --> 00:05.000\nPlain VTT\n";
    assert!(player.replace_text_track_webvtt(id, vtt, "en", Some("VTT")));
    let styled = player.active_styled_cues();
    assert_eq!(styled.len(), 1);
    assert_eq!(styled[0].text, "Plain VTT");
    assert_eq!(styled[0].play_res, None);
    assert_eq!(styled[0].alignment, SubtitleAlign::BottomCenter);

    // Replace WebVTT back with ASS.
    let ass2 = "[Events]\nDialogue: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,{\\an8}Back\n";
    assert!(player.replace_text_track_ass(id, ass2, "en", Some("ASS")));
    assert_eq!(player.active_styled_cues()[0].alignment, SubtitleAlign::TopCenter);

    // Failed player rejects new adds/replaces.
    lock(&player.shared.ctl).open(Err("boom".to_owned()));
    assert_eq!(player.add_text_track_ass(ass2, "ja", None), None);
    assert!(!player.replace_text_track_ass(id, ass, "en", None));
    assert!(player.remove_text_track(id));
    assert!(player.active_styled_cues().is_empty());
}

#[test]
fn player_native_add_text_track_accepts_ass_file_and_data_url() {
    let player = bare_player(Kind::Video);
    lock(&player.shared.ctl).time = 1.0;

    let data_ass = "data:text/x-ssa;charset=utf-8,%5BEvents%5D%0ADialogue%3A%200%2C0%3A00%3A00.00%2C0%3A00%3A03.00%2CDefault%2C%2C0%2C0%2C0%2C%2C%7B%5Can8%7DFrom%20data";
    let data_id = player.add_text_track(data_ass, "en", None).unwrap();
    assert_eq!(player.active_text_cue().as_deref(), Some("From data"));
    assert_eq!(player.active_styled_cues()[0].alignment, SubtitleAlign::TopCenter);

    // Mismatched MIME types are rejected.
    assert_eq!(player.add_text_track("data:text/vtt,%5BEvents%5D%0A", "en", None), None);
    assert_eq!(player.add_text_track("data:text/x-ssa,WEBVTT%0A", "en", None), None);

    // Local .ass file is auto-detected by header.
    let path = std::env::temp_dir().join(format!(
        "rune_ass_test_{}_{}.ass",
        std::process::id(),
        data_id
    ));
    let body = "[Script Info]\nPlayResX: 640\nPlayResY: 360\n[Events]\nDialogue: 0,0:00:00.00,0:00:03.00,Default,,0,0,0,,From file\n";
    std::fs::write(&path, body).unwrap();
    let file_id = player.add_text_track(&path.to_string_lossy(), "en", Some("File"));
    std::fs::remove_file(&path).ok();
    let file_id = file_id.unwrap();
    assert!(player.select_text_track(Some(file_id)));
    assert_eq!(player.active_text_cue().as_deref(), Some("From file"));
    assert_eq!(player.active_styled_cues()[0].play_res, Some((640, 360)));
}
