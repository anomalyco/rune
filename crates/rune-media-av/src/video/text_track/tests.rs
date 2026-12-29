use super::source::{decode_base64_bounded, parse_data_vtt_url, parse_file_url_to_path};
use super::webvtt::{
    MAX_WEBVTT_CUES, WebVttError, count_webvtt_cues, count_webvtt_cues_with_limits, parse_webvtt,
    parse_webvtt_with_limits,
};
use super::{MAX_WEBVTT_BYTES, TextTrackSlot, has_webvtt_header};
use crate::native_surface::NativeSurface;
use crate::video::{BACKEND, Control, Kind, MediaSource, Meta, Player, Shared, WakerSlot, backend};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
fn header_validation_and_empty_tracks() {
    assert!(has_webvtt_header("WEBVTT"));
    assert!(has_webvtt_header("\u{FEFF}WEBVTT"));
    assert!(has_webvtt_header("WEBVTT - Sample Title\n"));
    assert!(has_webvtt_header("WEBVTT\tmeta\r\n"));
    assert!(!has_webvtt_header(""));
    assert!(!has_webvtt_header("   WEBVTT"));
    assert!(!has_webvtt_header("WEBVTT2\n"));
    assert!(!has_webvtt_header("1\n00:00:01,000 --> 00:00:02,000\nSRT\n"));

    assert_eq!(parse_webvtt(""), Err(WebVttError::MissingHeader));
    assert_eq!(parse_webvtt("hello"), Err(WebVttError::MissingHeader));
    let empty = parse_webvtt("\u{FEFF}WEBVTT\nKind: captions\nLanguage: en\n\n").unwrap();
    assert!(empty.is_empty());
    assert_eq!(empty.next_boundary_after(0.0), None);
}

#[test]
fn parses_bom_metadata_note_style_region_and_line_endings() {
    let vtt = "\u{FEFF}WEBVTT - Intro\r\n\
Kind: captions\r\n\
Language: en\r\n\
\r\n\
NOTE Single-line comment\r\n\
\r\n\
NOTE\r\n\
00:00.000 --> 00:10.000\r\n\
Commented-out cue must be ignored\r\n\
\r\n\
STYLE\r\n\
::cue { color: yellow; }\r\n\
\r\n\
REGION\r\n\
id:r1\r\n\
width:40%\r\n\
\r\n\
NOTE1\r\n\
00:01.250 --> 00:03.500 align:start position:10% line:90%\r\n\
First line\r\n\
Second line\r\n\
\r\n\
01:02:03.456 --> 100:00:00.000 size:50%\r\n\
Long cue\r\n";

    let table = parse_webvtt(vtt).unwrap();
    assert_eq!(table.len(), 2);
    assert_eq!(table.cues()[0].start, 1.25);
    assert_eq!(table.cues()[0].end, 3.5);
    assert_eq!(table.cues()[0].text.as_ref(), "First line\nSecond line");
    assert_eq!(table.cues()[1].start, 3723.456);
    assert_eq!(table.cues()[1].end, 360_000.0);
    assert_eq!(table.cues()[1].text.as_ref(), "Long cue");

    // Lone CR line endings and missing blank line between cues.
    let cr = "WEBVTT\r\r00:00.290 --> 00:01.150\rAlpha\r00:01.150 --> 00:02.000\rBeta";
    let cr_table = parse_webvtt(cr).unwrap();
    assert_eq!(cr_table.active_at(0.29), vec!["Alpha"]);
    assert_eq!(cr_table.active_at(1.15), vec!["Beta"]);
}

#[test]
fn strips_inline_tags_and_decodes_entities_without_double_decoding() {
    let vtt = "WEBVTT\n\n\
00:00.000 --> 00:05.000\n\
<v.loud Alice Smith>Hello &amp; <b>bold</b> <i>italic</i> <c.yellow>hi</c></v>\n\
&lt;b&gt;not a tag&lt;/b&gt; &amp;lt; &nbsp; &quot;q&quot; &apos;a&apos; &#39; &#x27; &#x1F600;\n\
<00:01.000><lang en><ruby>漢<rt>かん</rt></ruby></lang> &lrm;&rlm;\n\
literal A & B &unknown; &#0; &#xD800; tail <unclosed";

    let table = parse_webvtt(vtt).unwrap();
    assert_eq!(table.len(), 1);
    let expected = concat!(
        "Hello & bold italic hi\n",
        "<b>not a tag</b> &lt; \u{00A0} \"q\" 'a' ' ' \u{1F600}\n",
        "漢かん \u{200E}\u{200F}\n",
        "literal A & B &unknown; &#0; &#xD800; tail <unclosed",
    );
    assert_eq!(table.cues()[0].text.as_ref(), expected);

    // Tag-only cue becomes empty and is skipped; NUL turns into U+FFFD.
    let edge = "WEBVTT\n\n00:00.000 --> 00:01.000\n<c></c>\n\n00:01.000 --> 00:02.000\na\0b\n";
    let edge_table = parse_webvtt(edge).unwrap();
    assert_eq!(edge_table.len(), 1);
    assert_eq!(edge_table.cues()[0].text.as_ref(), "a\u{FFFD}b");
}

#[test]
fn skips_malformed_cues_cleanly_and_enforces_limits() {
    let vtt = "WEBVTT\n\n\
orphan-id\n\n\
not a timing line\n\
still not a timing line\n\
skip body\n\n\
00:05.000 --> 00:02.000\n\
reversed\n\n\
00:02.000 --> 00:02.000\n\
zero duration\n\n\
00:01,000 --> 00:02,000\n\
srt comma\n\n\
00:01.5 --> 00:02.5\n\
short millis\n\n\
00:60.000 --> 01:01.000\n\
bad seconds\n\n\
60:00.000 --> 61:00.000\n\
bad minutes\n\n\
1:02:03.000 --> 1:02:04.000\n\
single digit hour\n\n\
00:01:02:03.000 --> 00:01:02:04.000\n\
four parts\n\n\
00:01.000 --> 00:02.000 --> 00:03.000\n\
double arrow\n\n\
999999999999999999999:00:00.000 --> 999999999999999999999:00:01.000\n\
overflow hours\n\n\
+1:00.000 --> 02:00.000\n\
leading plus\n\n\
00:01.000-->00:02.000\n\
Valid tight arrow\n";

    let table = parse_webvtt(vtt).unwrap();
    assert_eq!(table.len(), 1);
    assert_eq!(table.active_at(1.5), vec!["Valid tight arrow"]);

    // Byte and cue limits (exact boundary allowed, +1 rejected).
    let two_cues = "WEBVTT\n\n00:01.000 --> 00:02.000\nA\n\n00:02.000 --> 00:03.000\nB\n";
    assert_eq!(
        parse_webvtt_with_limits(two_cues, two_cues.len() - 1, 10),
        Err(WebVttError::InputTooLarge),
    );
    assert_eq!(
        parse_webvtt_with_limits(two_cues, two_cues.len(), 1),
        Err(WebVttError::TooManyCues),
    );
    let ok = parse_webvtt_with_limits(two_cues, two_cues.len(), 2).unwrap();
    assert_eq!(ok.len(), 2);
}

#[test]
fn overlapping_nested_cues_and_next_boundary_lookup() {
    // Deliberately unsorted input to confirm sorting by start time then source order.
    let vtt = "WEBVTT\n\n\
00:04.000 --> 00:06.000\nC\n\n\
00:01.000 --> 00:05.000\nA\n\n\
00:02.000 --> 00:03.000\nB\n\n\
00:01.000 --> 00:02.000\nA2\n";

    let table = parse_webvtt(vtt).unwrap();
    assert!(table.active_at(-1.0).is_empty());
    assert!(table.active_at(0.999).is_empty());
    assert_eq!(table.active_at(1.0), vec!["A", "A2"]);
    assert_eq!(table.active_at(2.0), vec!["A", "B"]);
    assert_eq!(table.active_at(3.0), vec!["A"]);
    assert_eq!(table.active_at(3.5), vec!["A"]);
    assert_eq!(table.active_at(4.0), vec!["A", "C"]);
    assert_eq!(table.active_at(5.0), vec!["C"]);
    assert!(table.active_at(6.0).is_empty());
    assert!(table.active_at(f64::NAN).is_empty());

    assert_eq!(table.next_boundary_after(0.0), Some(1.0));
    assert_eq!(table.next_boundary_after(1.0), Some(2.0));
    assert_eq!(table.next_boundary_after(2.5), Some(3.0));
    assert_eq!(table.next_boundary_after(5.0), Some(6.0));
    assert_eq!(table.next_boundary_after(6.0), None);
}

#[test]
fn player_seeks_forward_backward_and_wakes_only_on_cue_changes() {
    let player = bare_player(Kind::Video);
    let wakes = attach_counter(&player);
    assert_eq!(wakes.load(Ordering::Relaxed), 0);

    let vtt = "WEBVTT\n\n\
00:00.000 --> 00:01.000\nIntro\n\n\
00:01.000 --> 00:03.000\nMiddle\n\n\
00:02.000 --> 00:04.000\nOverlap\n";

    let id = player.add_text_track_webvtt(vtt, "en", Some("English")).unwrap();
    assert_eq!(player.active_text_track(), Some(id));
    assert_eq!(player.active_text_cue().as_deref(), Some("Intro"));
    let after_add = wakes.load(Ordering::Relaxed);
    assert_eq!(after_add, 1);

    // Seeking within the same cue keeps active text and does not spuriously wake.
    player.seek(0.5);
    assert_eq!(player.active_text_cue().as_deref(), Some("Intro"));
    assert_eq!(wakes.load(Ordering::Relaxed), after_add);

    // Forward seek across cue boundary wakes once.
    player.seek(1.5);
    assert_eq!(player.active_text_cues(), vec!["Middle"]);
    assert_eq!(wakes.load(Ordering::Relaxed), after_add + 1);

    // Forward seek into overlapping cues joins with newline.
    player.seek_fast(2.5);
    assert_eq!(player.active_text_cues(), vec!["Middle", "Overlap"]);
    assert_eq!(player.active_text_cue().as_deref(), Some("Middle\nOverlap"));
    assert_eq!(wakes.load(Ordering::Relaxed), after_add + 2);

    // Forward seek past all cues clears active cue.
    player.seek(10.0);
    assert!(player.active_text_cues().is_empty());
    assert_eq!(player.active_text_cue(), None);
    assert_eq!(wakes.load(Ordering::Relaxed), after_add + 3);

    // Backward seek restores earlier cue (and negative seek clamps to 0).
    player.seek(1.2);
    assert_eq!(player.active_text_cue().as_deref(), Some("Middle"));
    assert_eq!(wakes.load(Ordering::Relaxed), after_add + 4);

    player.seek(-5.0);
    assert_eq!(player.active_text_cue().as_deref(), Some("Intro"));
    assert_eq!(wakes.load(Ordering::Relaxed), after_add + 5);
}

#[test]
fn player_track_selection_replace_remove_clear_and_monotonic_ids() {
    let player = bare_player(Kind::Video);
    let en_vtt = "WEBVTT\n\n00:00.000 --> 00:05.000\nHello\n";
    let fr_vtt = "WEBVTT\n\n00:00.000 --> 00:05.000\nBonjour\n";
    let fr_v2 = "WEBVTT\n\n00:00.000 --> 00:05.000\nSalut\n";
    let es_vtt = "WEBVTT\n\n00:00.000 --> 00:05.000\nHola\n";

    // Disabling before adding is valid and a no-op; unknown ID returns false.
    assert!(player.select_text_track(None));
    assert!(!player.select_text_track(Some(99)));
    assert!(!player.remove_text_track(99));
    assert!(!player.replace_text_track_webvtt(99, en_vtt, "en", None));

    // First track auto-selects; second preserves selection.
    let en = player.add_text_track_webvtt(en_vtt, "en", Some("English")).unwrap();
    let fr = player.add_text_track_webvtt(fr_vtt, "fr", Some("French")).unwrap();
    assert_eq!(en, 1);
    assert_eq!(fr, 2);
    assert_eq!(player.active_text_track(), Some(en));
    assert_eq!(player.active_text_cue().as_deref(), Some("Hello"));

    // Switching tracks updates active cues immediately; selecting same track is a no-op.
    assert!(player.select_text_track(Some(fr)));
    assert_eq!(player.active_text_track(), Some(fr));
    assert_eq!(player.active_text_cue().as_deref(), Some("Bonjour"));
    assert!(player.select_text_track(Some(fr)));
    assert!(!player.select_text_track(Some(404)));

    // Replacing with invalid WebVTT returns false and leaves existing cue intact.
    assert!(!player.replace_text_track_webvtt(fr, "not-webvtt", "fr", None));
    assert_eq!(player.active_text_cue().as_deref(), Some("Bonjour"));

    // Replacing with identical metadata/cues is a no-op (no wake).
    let wakes = attach_counter(&player);
    let before = wakes.load(Ordering::Relaxed);
    assert!(player.replace_text_track_webvtt(fr, fr_vtt, "fr", Some("French")));
    assert_eq!(wakes.load(Ordering::Relaxed), before);

    // Replacing with updated cues refreshes active cue immediately and keeps track ID.
    assert!(player.replace_text_track_webvtt(fr, fr_v2, "fr", Some("French")));
    assert_eq!(player.active_text_track(), Some(fr));
    assert_eq!(player.active_text_cue().as_deref(), Some("Salut"));
    assert_eq!(wakes.load(Ordering::Relaxed), before + 1);

    // Explicit disable stays disabled when adding another track.
    assert!(player.select_text_track(None));
    assert_eq!(player.active_text_track(), None);
    assert_eq!(player.active_text_cue(), None);
    let es = player.add_text_track_webvtt(es_vtt, "es", Some("Spanish")).unwrap();
    assert_eq!(player.active_text_track(), None);

    // Removing active track clears selection & cues; removing inactive preserves active.
    assert!(player.select_text_track(Some(es)));
    assert!(player.remove_text_track(en));
    assert_eq!(player.active_text_track(), Some(es));
    assert!(player.remove_text_track(es));
    assert_eq!(player.active_text_track(), None);
    assert_eq!(player.active_text_cue(), None);

    // Clear removes remaining tracks; subsequent IDs remain strictly monotonic and auto-select.
    player.clear_text_tracks();
    let de = player.add_text_track_webvtt(en_vtt, "de", Some("German")).unwrap();
    assert!(de > es);
    assert_eq!(player.active_text_track(), Some(de));
}

#[test]
fn data_urls_base64_file_urls_and_local_paths() {
    assert_eq!(decode_base64_bounded("V0VCVlRU", 16).as_deref(), Some(b"WEBVTT".as_slice()));
    assert_eq!(decode_base64_bounded("V0VCVlRU", 5), None);
    assert_eq!(decode_base64_bounded("QQ==", 4).as_deref(), Some(b"A".as_slice()));
    assert_eq!(decode_base64_bounded("QQ", 4).as_deref(), Some(b"A".as_slice()));
    assert_eq!(decode_base64_bounded("QUI=", 4).as_deref(), Some(b"AB".as_slice()));
    assert_eq!(decode_base64_bounded("QQ=", 4), None);
    assert_eq!(decode_base64_bounded("Q=", 4), None);
    assert_eq!(decode_base64_bounded("===", 4), None);
    assert_eq!(decode_base64_bounded("QQ=Q", 4), None);

    let b64_url = "data:text/vtt;charset=utf-8;base64,V0VCVlRUCgowMDowMS4wMDAgLS0+IDAwOjAzLjAwMApIZWxsbyBmcm9tIGJhc2U2NCEK";
    assert!(parse_data_vtt_url(b64_url).unwrap().contains("Hello from base64!"));
    let pct_url = "DATA:TEXT/VTT,WEBVTT%0A%0A00:01.000%20--%3E%2000:02.000%0APercent";
    assert!(parse_data_vtt_url(pct_url).unwrap().contains("Percent"));
    assert_eq!(parse_data_vtt_url("data:text/plain,WEBVTT"), None);
    assert_eq!(parse_data_vtt_url("data:text/vtt;charset=latin1,WEBVTT"), None);
    assert_eq!(parse_data_vtt_url("data:text/vtt,bad%ZZ"), None);

    assert_eq!(parse_file_url_to_path("file://"), None);
    assert_eq!(parse_file_url_to_path("file:///"), None);
    assert_eq!(parse_file_url_to_path("file://example.com/subs/en.vtt"), None);
    assert_eq!(parse_file_url_to_path("file:////server/share/en.vtt"), None);
    assert_eq!(parse_file_url_to_path("file:///%2fserver/share/en.vtt"), None);
    assert_eq!(parse_file_url_to_path("file:///tmp/en.vtt?v=1"), None);
    assert_eq!(parse_file_url_to_path("file:///tmp/en.vtt#t=1"), None);
    assert_eq!(parse_file_url_to_path("file:///tmp/en%00.vtt"), None);

    #[cfg(not(target_os = "windows"))]
    {
        assert_eq!(
            parse_file_url_to_path("file:///tmp/my%20subs/en.vtt"),
            Some(PathBuf::from("/tmp/my subs/en.vtt")),
        );
        assert_eq!(
            parse_file_url_to_path("file://localhost/tmp/en.vtt"),
            Some(PathBuf::from("/tmp/en.vtt")),
        );
    }
    #[cfg(target_os = "windows")]
    {
        assert_eq!(
            parse_file_url_to_path("file:///C:/my%20subs/en.vtt"),
            Some(PathBuf::from(r"C:\my subs\en.vtt")),
        );
        assert_eq!(
            parse_file_url_to_path("file://localhost/C:/subs/en.vtt"),
            Some(PathBuf::from(r"C:\subs\en.vtt")),
        );
    }

    let player = bare_player(Kind::Video);
    assert_eq!(player.add_text_track("https://example.com/en.vtt", "en", None), None);
    assert_eq!(player.add_text_track("http://example.com/en.vtt", "en", None), None);
    assert_eq!(player.add_text_track("blob:https://example.com/1", "en", None), None);
    assert_eq!(player.add_text_track("   ", "en", None), None);
    assert_eq!(player.add_text_track("//server/share/en.vtt", "en", None), None);
    assert_eq!(player.add_text_track(r"\\server\share\en.vtt", "en", None), None);

    let data_id = player.add_text_track(b64_url, "en", Some("Data")).unwrap();
    player.seek(2.0);
    assert_eq!(player.active_text_cue().as_deref(), Some("Hello from base64!"));
    assert!(player.replace_text_track(data_id, pct_url, "en", Some("Pct")));
    player.seek(1.5);
    assert_eq!(player.active_text_cue().as_deref(), Some("Percent"));

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);
    let unique = format!(
        "rune-media-av-vtt-{}-{}.vtt",
        std::process::id(),
        TEMP_SEQ.fetch_add(1, Ordering::Relaxed),
    );
    let path = std::env::temp_dir().join(unique);
    std::fs::write(&path, "WEBVTT\n\n00:01.000 --> 00:02.000\nFrom disk\n").unwrap();
    let path_str = path.to_string_lossy().into_owned();
    let encoded = path_str.replace('\\', "/").replace('%', "%25").replace(' ', "%20");
    let file_url = if cfg!(target_os = "windows") {
        format!("file:///{encoded}")
    } else {
        format!("file://{encoded}")
    };

    let disk_id = player.add_text_track(&path_str, "en", Some("Disk"));
    let url_id = player.add_text_track(&file_url, "en", Some("FileUrl"));
    std::fs::remove_file(&path).ok();

    let disk_id = disk_id.expect("local path track should load");
    let url_id = url_id.expect("file:// track should load");
    assert!(player.select_text_track(Some(disk_id)));
    assert_eq!(player.active_text_cue().as_deref(), Some("From disk"));
    assert!(player.select_text_track(Some(url_id)));
    assert_eq!(player.active_text_cue().as_deref(), Some("From disk"));
}

#[test]
fn failed_player_rejects_adds_and_replaces_and_virtual_clock_advances_cues() {
    let player = bare_player(Kind::Video);
    let vtt = "WEBVTT\n\n00:01.000 --> 00:02.000\nTick one\n\n00:03.000 --> 00:04.000\nTick two\n";
    let id = player.add_text_track_webvtt(vtt, "en", None).unwrap();
    let wakes = attach_counter(&player);
    let base_wakes = wakes.load(Ordering::Relaxed);

    {
        let mut ctl = crate::lock::lock(&player.shared.ctl);
        ctl.open(Ok(Meta { duration: 10.0, size: Some((16, 16)), frame: Some(0.25), sound: false }));
    }
    player.play();
    let advance = |t: f64| {
        crate::lock::lock(&player.shared.ctl).advance_virtual(t);
        player.shared.settle(false);
    };
    advance(0.0);
    assert_eq!(player.active_text_cue(), None);
    let w0 = wakes.load(Ordering::Relaxed);
    assert!(w0 > base_wakes);

    advance(1.5);
    assert_eq!(player.active_text_cue().as_deref(), Some("Tick one"));
    assert_eq!(wakes.load(Ordering::Relaxed), w0 + 1);

    advance(2.5);
    assert_eq!(player.active_text_cue(), None);
    assert_eq!(wakes.load(Ordering::Relaxed), w0 + 2);

    advance(3.5);
    assert_eq!(player.active_text_cue().as_deref(), Some("Tick two"));
    assert_eq!(wakes.load(Ordering::Relaxed), w0 + 3);

    // clamp_due_for_text_tracks tightens a far deadline while leaving None untouched.
    let now = rune_core::time::now();
    let far = now + Duration::from_secs(10);
    let clamped = player.shared.clamp_due_for_text_tracks(Some(far), true).unwrap();
    assert!(clamped < far);
    assert_eq!(player.shared.clamp_due_for_text_tracks(None, true), None);
    assert_eq!(player.shared.clamp_due_for_text_tracks(Some(far), false), Some(far));

    // Failed clips reject new adds/replaces while still allowing disable/remove/clear.
    crate::lock::lock(&player.shared.ctl).fail("boom".into());
    assert_eq!(player.add_text_track_webvtt(vtt, "fr", None), None);
    assert_eq!(player.add_text_track("data:text/vtt;base64,V0VCVlRU", "fr", None), None);
    assert!(!player.replace_text_track_webvtt(id, vtt, "fr", None));
    assert!(!player.replace_text_track(id, "data:text/vtt;base64,V0VCVlRU", "fr", None));
    assert!(player.select_text_track(None));
    assert!(player.remove_text_track(id));
    player.clear_text_tracks();
}

#[test]
fn preserves_unmatched_open_angle_brackets_across_multiline_utf8() {
    let vtt = "WEBVTT\n\n\
00:00.000 --> 00:01.000\n\
1 < 2\n\
café 🚀\n\n\
00:01.000 --> 00:02.000\n\
<i>hi</i> & x < y\n\n\
00:02.000 --> 00:03.000\n\
a < b & <i>café</i> 🚀\n\n\
00:03.000 --> 00:04.000\n\
a < b\n\
<i>second line 🚀</i>\n\n\
00:04.000 --> 00:05.000\n\
a < b &lt; c <a <b <\n\n\
00:05.000 --> 00:06.000\n\
<>\n\n\
00:06.000 --> 00:07.000\n\
<\n\n\
00:07.000 --> 00:08.000\n\
a > b\n";

    let table = parse_webvtt(vtt).unwrap();
    let texts: Vec<&str> = table.cues().iter().map(|c| c.text.as_ref()).collect();
    assert_eq!(
        texts,
        vec![
            "1 < 2\ncafé 🚀",
            "hi & x < y",
            "a < b & café 🚀",
            "a < b\nsecond line 🚀",
            "a < b < c <a <b <",
            "<",
            "a > b",
        ],
    );
}

#[test]
fn cue_getters_do_not_swallow_transitions_before_settle() {
    let player = bare_player(Kind::Video);
    let vtt = "WEBVTT\n\n00:01.000 --> 00:02.000\nFirst\n\n00:03.000 --> 00:04.000\nSecond\n";
    assert!(player.add_text_track_webvtt(vtt, "en", None).is_some());
    let wakes = attach_counter(&player);
    let win_wake = rune_core::live::Wake::new(Arc::new(|| {}));
    crate::lock::lock(&player.shared.wakes).push(Arc::downgrade(&win_wake));

    {
        let mut ctl = crate::lock::lock(&player.shared.ctl);
        ctl.open(Ok(Meta { duration: 10.0, size: Some((16, 16)), frame: Some(0.25), sound: false }));
    }
    player.play();
    crate::lock::lock(&player.shared.ctl).advance_virtual(0.0);
    player.shared.settle(true);
    let _ = win_wake.take_visible();
    assert_eq!(player.active_text_cue(), None);

    let generation = || crate::lock::lock(&player.shared.ctl).generation;
    let g0 = generation();
    let w0 = wakes.load(Ordering::Relaxed);

    // `active_text_cue` returns the updated cue without consuming the transition for `settle`.
    crate::lock::lock(&player.shared.ctl).advance_virtual(1.5);
    assert_eq!(player.active_text_cue().as_deref(), Some("First"));
    assert_eq!(generation(), g0);
    assert_eq!(wakes.load(Ordering::Relaxed), w0);
    assert!(!win_wake.take_visible());

    player.shared.settle(true);
    assert_eq!(generation(), g0 + 1);
    assert_eq!(wakes.load(Ordering::Relaxed), w0 + 1);
    assert!(win_wake.take_visible());

    player.shared.settle(true);
    assert_eq!(generation(), g0 + 1);
    assert_eq!(wakes.load(Ordering::Relaxed), w0 + 1);
    assert!(!win_wake.take_visible());

    // `active_text_cues` across cue exit preserves the transition for `settle`.
    crate::lock::lock(&player.shared.ctl).advance_virtual(2.5);
    assert!(player.active_text_cues().is_empty());
    assert_eq!(generation(), g0 + 1);
    assert_eq!(wakes.load(Ordering::Relaxed), w0 + 1);
    assert!(!win_wake.take_visible());

    player.shared.settle(true);
    assert_eq!(generation(), g0 + 2);
    assert_eq!(wakes.load(Ordering::Relaxed), w0 + 2);
    assert!(win_wake.take_visible());

    // `active_text_cues` across cue entry also preserves `sync_text_tracks() == true`.
    crate::lock::lock(&player.shared.ctl).advance_virtual(3.5);
    assert_eq!(player.active_text_cues(), vec!["Second"]);
    assert_eq!(generation(), g0 + 2);
    assert!(player.shared.sync_text_tracks());
    assert_eq!(generation(), g0 + 3);
    assert!(!player.shared.sync_text_tracks());
    player.shared.settle(true);
    assert_eq!(wakes.load(Ordering::Relaxed), w0 + 3);
    assert!(win_wake.take_visible());
}

#[test]
fn count_webvtt_cues_matches_native_limits_and_skips_ignored_blocks() {
    assert_eq!(count_webvtt_cues(""), Err(WebVttError::MissingHeader));
    assert_eq!(count_webvtt_cues("hello"), Err(WebVttError::MissingHeader));

    let vtt = "WEBVTT\n\n\
NOTE ignored comment\n\n\
STYLE\n::cue { color: white; }\n\n\
REGION\nid:r1\n\n\
00:05.000 --> 00:01.000\nreversed\n\n\
00:01.000 --> 00:02.000\n<c></c>\n\n\
00:02.000 --> 00:03.000\nFirst\n\n\
00:03.000 --> 00:04.000\nx < y\n";

    assert_eq!(count_webvtt_cues_with_limits(vtt, vtt.len() - 1, 10), Err(WebVttError::InputTooLarge));
    assert_eq!(count_webvtt_cues_with_limits(vtt, vtt.len(), 1), Err(WebVttError::TooManyCues));
    let counted = count_webvtt_cues_with_limits(vtt, vtt.len(), 2).unwrap();
    let parsed = parse_webvtt_with_limits(vtt, vtt.len(), 2).unwrap();
    assert_eq!(counted, 2);
    assert_eq!(counted, parsed.len());

    // Exact MAX_WEBVTT_CUES boundary accepted; MAX_WEBVTT_CUES + 1 rejected well below 8 MiB.
    let mut at_limit = String::from("WEBVTT\n\n");
    let cue = "00:00.000-->00:00.001\na\n";
    at_limit.reserve(cue.len() * (MAX_WEBVTT_CUES + 1));
    for _ in 0..MAX_WEBVTT_CUES {
        at_limit.push_str(cue);
    }
    assert!(at_limit.len() + cue.len() <= MAX_WEBVTT_BYTES);
    assert_eq!(count_webvtt_cues(&at_limit), Ok(MAX_WEBVTT_CUES));
    at_limit.push_str(cue);
    assert_eq!(count_webvtt_cues(&at_limit), Err(WebVttError::TooManyCues));
}
