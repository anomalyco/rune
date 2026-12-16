//! Host-side tests for Android `InputConnection.commitContent` MIME filtering, size caps,
//! container validation, `EditorInfo.contentMimeTypes` opt-in, secure-field rejection, and
//! synchronous rich-content delivery through `Runtime`.

use crate::clipboard::{ClipboardContent, MAX_FORMAT_BYTES, MAX_IMAGE_BYTES};
use crate::edit::TextEdit;
use crate::{Cx, El, Env, InputMode, Runtime, TextStyle, TouchPhase, col, el, text_input};

use super::commit_content::*;
use super::editor::*;
use super::machine::{self, Effect, Event, State};

fn sample_png() -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&2u32.to_be_bytes());
    png.extend_from_slice(&3u32.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0]);
    png
}

fn sample_gif() -> Vec<u8> {
    b"GIF89a\x04\x00\x03\x00\x00\x00\x00".to_vec()
}

fn sample_jpeg() -> Vec<u8> {
    vec![
        0xff, 0xd8, // SOI
        0xff, 0xc0, // SOF0
        0x00, 0x0b, // length = 11
        0x08, // 8-bit precision
        0x00, 0x03, // height = 3
        0x00, 0x04, // width = 4
        0x01, 0x01, 0x11, 0x00, // 1 component
    ]
}

fn sample_webp() -> Vec<u8> {
    let mut webp = b"RIFF".to_vec();
    webp.extend_from_slice(&22u32.to_le_bytes());
    webp.extend_from_slice(b"WEBP");
    webp.extend_from_slice(b"VP8 ");
    webp.extend_from_slice(&10u32.to_le_bytes());
    webp.extend_from_slice(&[0x00, 0x00, 0x00]); // keyframe tag (bit 0 == 0)
    webp.extend_from_slice(&[0x9d, 0x01, 0x2a]); // VP8 sync code
    webp.extend_from_slice(&4u16.to_le_bytes()); // width = 4
    webp.extend_from_slice(&3u16.to_le_bytes()); // height = 3
    webp
}

fn attach_resumed_host() -> State {
    let mut host = State::default();
    machine::step(&mut host, Event::Resumed);
    machine::step(
        &mut host,
        Event::SurfaceCreated {
            width_px: 1080,
            height_px: 2400,
            scale: 3.0,
            dark: true,
        },
    );
    machine::step(&mut host, Event::Frame);
    host
}

fn sync_host<S: 'static>(rt: &mut Runtime<S>, host: &mut State) -> Vec<Effect> {
    let snap = sample_editor(rt.core_mut());
    machine::step(
        host,
        Event::FrameDone {
            drew: true,
            animating: false,
            wake_after_secs: None,
            editor: snap.config,
            ime_restart: snap.reset,
            field_tap: snap.field_tap,
        },
    )
    .into_iter()
    .collect()
}

fn tap_key<S: 'static>(rt: &mut Runtime<S>, id: u64, key: &str, t: f64) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing key {key:?}"));
    rt.touch(id, TouchPhase::Started, x, y, t);
    rt.frame(0.016);
    rt.touch(id, TouchPhase::Ended, x, y, t + 0.04);
    rt.frame(0.016);
}

#[test]
fn mime_filtering_accepts_supported_images_and_rejects_everything_else() {
    assert_eq!(
        SUPPORTED_MIME_TYPES,
        ["image/png", "image/jpeg", "image/gif", "image/webp"]
    );
    assert_eq!(canonical_mime("image/png"), Some("image/png"));
    assert_eq!(canonical_mime("IMAGE/PNG; charset=binary"), Some("image/png"));
    assert_eq!(canonical_mime("  image/jpeg "), Some("image/jpeg"));
    assert_eq!(canonical_mime("image/jpg"), Some("image/jpeg"));
    assert_eq!(canonical_mime("image/gif"), Some("image/gif"));
    assert_eq!(canonical_mime("Image/WebP; q=0.9"), Some("image/webp"));

    for rejected in [
        "",
        "   ",
        "image/*",
        "*/*",
        "text/plain",
        "text/html",
        "image/svg+xml",
        "image/bmp",
        "image/tiff",
        "application/pdf",
        "application/octet-stream",
        "video/mp4",
    ] {
        assert_eq!(
            canonical_mime(rejected),
            None,
            "MIME {rejected:?} must be rejected"
        );
    }
}

#[test]
fn payload_validation_enforces_size_cap_container_headers_and_link_sanitization() {
    assert_eq!(MAX_CONTENT_BYTES, 25 * 1024 * 1024);
    assert!(MAX_CONTENT_BYTES <= MAX_IMAGE_BYTES);
    assert!(MAX_CONTENT_BYTES <= MAX_FORMAT_BYTES);

    // Empty payload is always rejected.
    assert!(build_clipboard_content("image/png", Vec::new(), None).is_none());

    // Oversized payload (> 25 MiB) is rejected before decoding.
    let mut oversized_gif = sample_gif();
    oversized_gif.resize(MAX_CONTENT_BYTES + 1, 0);
    assert!(build_clipboard_content("image/gif", oversized_gif, None).is_none());

    // Exact 25 MiB cap is permitted when header is valid.
    let mut at_cap_gif = sample_gif();
    at_cap_gif.resize(MAX_CONTENT_BYTES, 0);
    let capped = build_clipboard_content("image/gif", at_cap_gif, None)
        .expect("payload at exact 25 MiB cap should pass");
    assert_eq!(
        capped.custom_type("image/gif").map(<[u8]>::len),
        Some(MAX_CONTENT_BYTES)
    );

    // PNG populates both ClipboardImage and raw custom_type("image/png").
    let png = sample_png();
    let png_content = build_clipboard_content("image/png", png.clone(), None)
        .expect("valid PNG should assemble");
    assert_eq!(png_content.text(), "");
    assert!(!png_content.has_plain());
    assert_eq!(png_content.image().map(|img| img.size()), Some((2, 3)));
    assert_eq!(png_content.custom_type("image/png"), Some(png.as_slice()));
    assert_eq!(png_content.offered_types(), ["image/png"]);
    assert_eq!(png_content.url(), None);

    // GIF preserves raw bytes and sanitized https:// linkUri while keeping text empty.
    let gif = sample_gif();
    let gif_content = build_clipboard_content(
        "image/gif",
        gif.clone(),
        Some("https://tenor.com/view/cat-123"),
    )
    .expect("valid GIF with https link should assemble");
    assert_eq!(gif_content.text(), "");
    assert!(!gif_content.has_plain());
    assert!(gif_content.image().is_none());
    assert_eq!(gif_content.custom_type("image/gif"), Some(gif.as_slice()));
    assert_eq!(gif_content.offered_types(), ["image/gif"]);
    assert_eq!(gif_content.url(), Some("https://tenor.com/view/cat-123"));

    // Unsafe linkUri (javascript:, file://) is stripped without dropping the valid image.
    let stripped = build_clipboard_content("image/gif", gif.clone(), Some("javascript:alert(1)"))
        .expect("unsafe linkUri must be stripped cleanly");
    assert_eq!(stripped.url(), None);
    assert_eq!(stripped.text(), "");
    assert_eq!(stripped.custom_type("image/gif"), Some(gif.as_slice()));

    let stripped_file =
        build_clipboard_content("image/gif", gif.clone(), Some("file:///etc/passwd"))
            .expect("file:// linkUri must be stripped cleanly");
    assert_eq!(stripped_file.url(), None);
    assert_eq!(stripped_file.custom_type("image/gif"), Some(gif.as_slice()));

    // JPEG and WebP pass container probing and preserve raw bytes.
    let jpeg = sample_jpeg();
    let jpeg_content = build_clipboard_content("IMAGE/JPG", jpeg.clone(), None)
        .expect("valid JPEG should assemble");
    assert_eq!(jpeg_content.custom_type("image/jpeg"), Some(jpeg.as_slice()));
    assert_eq!(jpeg_content.offered_types(), ["image/jpeg"]);

    let webp = sample_webp();
    let webp_content = build_clipboard_content("image/webp", webp.clone(), None)
        .expect("valid WebP should assemble");
    assert_eq!(webp_content.custom_type("image/webp"), Some(webp.as_slice()));
    assert_eq!(webp_content.offered_types(), ["image/webp"]);

    // Spoofed MIME / mismatched container magic / zero-dim bomb must be rejected.
    assert!(build_clipboard_content("image/png", gif.clone(), None).is_none());
    assert!(build_clipboard_content("image/gif", png.clone(), None).is_none());
    assert!(build_clipboard_content("image/jpeg", png, None).is_none());
    assert!(build_clipboard_content("image/webp", b"<html>nope</html>".to_vec(), None).is_none());
    assert!(build_clipboard_content("image/gif", b"GIF89a\x00\x00\x03\x00".to_vec(), None).is_none());
    assert!(build_clipboard_content("image/svg+xml", b"<svg/>".to_vec(), None).is_none());
}

#[test]
fn editor_config_clamps_accepts_content_false_on_secure_fields() {
    let plain =
        editor_config_with_content(InputMode::Text, false, false, None, true, None, None).unwrap();
    assert!(plain.accepts_content);

    for mode in [
        InputMode::Text,
        InputMode::Email,
        InputMode::Numeric,
        InputMode::Decimal,
    ] {
        let secure =
            editor_config_with_content(mode, true, true, None, true, None, None).unwrap();
        assert!(
            !secure.accepts_content,
            "secure {mode:?} field must never advertise contentMimeTypes"
        );
    }

    assert_eq!(
        editor_config_with_content(InputMode::None, false, false, None, true, None, None),
        None
    );
}

struct ChatForm {
    plain: TextEdit,
    composer: TextEdit,
    password: TextEdit,
    read_only: TextEdit,
    disabled: TextEdit,
    accept_paste: bool,
    composer_received: Vec<ClipboardContent>,
    password_received: Vec<ClipboardContent>,
    root_received: Vec<ClipboardContent>,
}

impl Default for ChatForm {
    fn default() -> Self {
        Self {
            plain: TextEdit::default(),
            composer: TextEdit::default(),
            password: TextEdit::new("").secure(),
            read_only: TextEdit::new("locked"),
            disabled: TextEdit::new("disabled"),
            accept_paste: true,
            composer_received: Vec::new(),
            password_received: Vec::new(),
            root_received: Vec::new(),
        }
    }
}

fn chat_view(s: &ChatForm, _: &mut Cx<ChatForm>) -> El {
    let st = TextStyle::new(14.0, 400.0);
    col()
        .size(360.0, 600.0)
        .on_paste_content(|st: &mut ChatForm, content, _| {
            st.root_received.push(content.clone());
        })
        .child(
            text_input(&s.plain, st)
                .key("plain")
                .size(280.0, 40.0)
                .on_edit(|st: &mut ChatForm| &mut st.plain),
        )
        .child(
            text_input(&s.composer, st)
                .key("composer")
                .size(280.0, 40.0)
                .on_edit(|st: &mut ChatForm| &mut st.composer)
                .on_input_paste(|st: &mut ChatForm, content, _| {
                    st.composer_received.push(content.clone());
                    st.accept_paste
                }),
        )
        .child(
            text_input(&s.password, st)
                .key("password")
                .single_line()
                .secure()
                .size(280.0, 40.0)
                .on_edit(|st: &mut ChatForm| &mut st.password)
                .on_input_paste(|st: &mut ChatForm, content, _| {
                    st.password_received.push(content.clone());
                    true
                }),
        )
        .child(
            text_input(&s.read_only, st)
                .key("read_only")
                .read_only(true)
                .size(280.0, 40.0)
                .on_edit(|st: &mut ChatForm| &mut st.read_only)
                .on_input_paste(|st: &mut ChatForm, content, _| {
                    st.composer_received.push(content.clone());
                    true
                }),
        )
        .child(
            text_input(&s.disabled, st)
                .key("disabled")
                .disabled(true)
                .size(280.0, 40.0)
                .on_edit(|st: &mut ChatForm| &mut st.disabled)
                .on_input_paste(|st: &mut ChatForm, content, _| {
                    st.composer_received.push(content.clone());
                    true
                }),
        )
}

#[test]
fn runtime_commit_content_delivers_to_paste_hook_and_rejects_plain_secure_and_declined() {
    let mut rt = Runtime::new(
        ChatForm::default(),
        chat_view,
        (360.0, 600.0),
        Env::new(true, 3.0),
    );
    rt.frame(0.0);
    let mut host = attach_resumed_host();

    // 1. Plain field without on_input_paste does not advertise contentMimeTypes and rejects
    //    commitContent without leaking to root on_paste_content.
    tap_key(&mut rt, 1, "plain", 0.0);
    let plain_cfg = active_editor_config(rt.core()).unwrap();
    assert!(!plain_cfg.accepts_content);
    assert_eq!(
        sync_host(&mut rt, &mut host),
        [Effect::SetIme {
            editor: Some(plain_cfg),
            restart: true,
        }]
    );
    assert!(!dispatch_commit_content(
        &mut rt,
        "image/png",
        sample_png(),
        None
    ));
    assert!(rt.state.root_received.is_empty());

    // 2. Switching focus to composer (with on_input_paste) restarts IME with accepts_content=true.
    tap_key(&mut rt, 2, "composer", 0.2);
    let composer_cfg = active_editor_config(rt.core()).unwrap();
    assert!(composer_cfg.accepts_content);
    assert_eq!(
        sync_host(&mut rt, &mut host),
        [Effect::SetIme {
            editor: Some(composer_cfg),
            restart: true,
        }]
    );

    // Deliver PNG -> handler accepts -> returns true and exposes both image() and custom_type().
    let png = sample_png();
    assert!(dispatch_commit_content(
        &mut rt,
        "image/png",
        png.clone(),
        None
    ));
    let got_png = rt.state.composer_received.pop().expect("PNG delivered");
    assert_eq!(got_png.image().map(|i| i.size()), Some((2, 3)));
    assert_eq!(got_png.custom_type("image/png"), Some(png.as_slice()));
    assert!(rt.state.root_received.is_empty());

    // Deliver GIF with linkUri -> handler accepts -> returns true with raw GIF bytes + URL.
    let gif = sample_gif();
    assert!(dispatch_commit_content(
        &mut rt,
        "image/gif",
        gif.clone(),
        Some("https://giphy.com/gifs/abc")
    ));
    let got_gif = rt.state.composer_received.pop().expect("GIF delivered");
    assert_eq!(got_gif.custom_type("image/gif"), Some(gif.as_slice()));
    assert_eq!(got_gif.url(), Some("https://giphy.com/gifs/abc"));
    assert_eq!(got_gif.text(), "");

    // Deliver JPEG and WebP -> accepted.
    assert!(dispatch_commit_content(
        &mut rt,
        "image/jpeg",
        sample_jpeg(),
        None
    ));
    assert_eq!(
        rt.state
            .composer_received
            .pop()
            .and_then(|c| c.custom_type("image/jpeg").map(<[u8]>::len)),
        Some(sample_jpeg().len())
    );
    assert!(dispatch_commit_content(
        &mut rt,
        "image/webp",
        sample_webp(),
        None
    ));
    assert_eq!(
        rt.state
            .composer_received
            .pop()
            .and_then(|c| c.custom_type("image/webp").map(<[u8]>::len)),
        Some(sample_webp().len())
    );

    // Unsupported MIME or oversized payload on composer returns false without invoking handler.
    assert!(!dispatch_commit_content(
        &mut rt,
        "image/svg+xml",
        b"<svg/>".to_vec(),
        None
    ));
    let mut too_big = sample_gif();
    too_big.resize(MAX_CONTENT_BYTES + 1, 0);
    assert!(!dispatch_commit_content(&mut rt, "image/gif", too_big, None));
    assert!(rt.state.composer_received.is_empty());

    // When the focused field's on_input_paste declines (returns false), commitContent returns
    // false and does not leak to root on_paste_content or insert text.
    rt.update(|s, _| s.accept_paste = false);
    rt.frame(0.016);
    assert!(!dispatch_commit_content(
        &mut rt,
        "image/gif",
        sample_gif(),
        Some("https://tenor.com/view/ignored")
    ));
    assert_eq!(rt.state.composer_received.len(), 1);
    rt.state.composer_received.clear();
    assert_eq!(rt.state.composer.text, "");
    assert!(rt.state.root_received.is_empty());

    // 3. Secure password field NEVER advertises accepts_content and NEVER invokes on_input_paste.
    tap_key(&mut rt, 3, "password", 0.4);
    assert!(rt.has_secure_focus());
    let pw_cfg = active_editor_config(rt.core()).unwrap();
    assert!(!pw_cfg.accepts_content);
    assert_eq!(
        sync_host(&mut rt, &mut host),
        [Effect::SetIme {
            editor: Some(pw_cfg),
            restart: true,
        }]
    );
    assert!(!dispatch_commit_content(
        &mut rt,
        "image/png",
        sample_png(),
        None
    ));
    assert!(rt.state.password_received.is_empty());
    assert!(rt.state.root_received.is_empty());

    // 4. Read-only and disabled fields reject commitContent even when focused programmatically.
    rt.update(|s, _| {
        s.password.focused = false;
        s.read_only.focused = true;
    });
    rt.frame(0.016);
    assert_eq!(active_editor_config(rt.core()), None);
    assert!(!dispatch_commit_content(
        &mut rt,
        "image/png",
        sample_png(),
        None
    ));
    assert!(rt.state.composer_received.is_empty());
    assert!(rt.state.root_received.is_empty());

    rt.update(|s, _| {
        s.read_only.focused = false;
        s.disabled.focused = true;
    });
    rt.frame(0.016);
    assert_eq!(active_editor_config(rt.core()), None);
    assert!(!dispatch_commit_content(
        &mut rt,
        "image/png",
        sample_png(),
        None
    ));
    assert!(rt.state.composer_received.is_empty());
    assert!(rt.state.root_received.is_empty());
}

#[test]
fn app_owned_ime_cursor_routes_commit_content_only_when_root_has_on_paste_content() {
    #[derive(Default)]
    struct RichCanvas {
        received: Vec<ClipboardContent>,
    }

    fn rich_view(_: &RichCanvas, _: &mut Cx<RichCanvas>) -> El {
        col()
            .size(360.0, 200.0)
            .on_paste_content(|s: &mut RichCanvas, content, _| {
                s.received.push(content.clone());
            })
            .child(el().key("caret").size(2.0, 18.0).ime_cursor())
    }

    let mut rich_rt = Runtime::new(
        RichCanvas::default(),
        rich_view,
        (360.0, 200.0),
        Env::new(true, 3.0),
    );
    rich_rt.frame(0.0);
    let cfg = active_editor_config(rich_rt.core()).unwrap();
    assert!(cfg.accepts_content);
    let gif = sample_gif();
    assert!(dispatch_commit_content(
        &mut rich_rt,
        "image/gif",
        gif.clone(),
        None
    ));
    assert_eq!(rich_rt.state.received.len(), 1);
    assert_eq!(
        rich_rt.state.received[0].custom_type("image/gif"),
        Some(gif.as_slice())
    );

    // App-owned ime_cursor with plain root on_paste (not on_paste_content) rejects commitContent.
    fn plain_view(_: &Vec<String>, _: &mut Cx<Vec<String>>) -> El {
        col()
            .size(360.0, 200.0)
            .on_paste(|s: &mut Vec<String>, text, _| s.push(text.to_owned()))
            .child(el().key("caret").size(2.0, 18.0).ime_cursor())
    }

    let mut plain_rt = Runtime::new(
        Vec::<String>::new(),
        plain_view,
        (360.0, 200.0),
        Env::new(true, 3.0),
    );
    plain_rt.frame(0.0);
    let plain_cfg = active_editor_config(plain_rt.core()).unwrap();
    assert!(!plain_cfg.accepts_content);
    assert!(!dispatch_commit_content(
        &mut plain_rt,
        "image/gif",
        sample_gif(),
        None
    ));
    assert!(plain_rt.state.is_empty());
}

#[test]
fn pending_focus_transition_to_secure_or_other_target_drops_commit_content_at_delivery() {
    let mut rt = Runtime::new(
        ChatForm::default(),
        chat_view,
        (360.0, 600.0),
        Env::new(true, 3.0),
    );
    rt.frame(0.0);

    // 1. Queued touch tap moving focus from non-secure composer to secure password before the
    //    frame drains: pre-frame focus is still composer, but delivery must see focus moved to
    //    the secure field and drop without invoking password's or composer's paste hook.
    tap_key(&mut rt, 1, "composer", 0.0);
    assert!(!rt.has_secure_focus());
    assert!(rt.core().accepts_commit_content());
    let (pw_x, pw_y) = rt.find("password").expect("missing password");
    rt.touch(2, TouchPhase::Started, pw_x, pw_y, 0.2);
    rt.touch(2, TouchPhase::Ended, pw_x, pw_y, 0.24);
    assert!(
        !rt.has_secure_focus() && rt.core().accepts_commit_content(),
        "focus transition must still be pending before dispatch_commit_content runs its frame"
    );
    assert!(!dispatch_commit_content(
        &mut rt,
        "image/png",
        sample_png(),
        None
    ));
    assert!(rt.has_secure_focus());
    assert!(rt.state.password_received.is_empty());
    assert!(rt.state.composer_received.is_empty());
    assert!(rt.state.root_received.is_empty());

    // 2. Pending model focus switch onto secure password via update() before commit: delivery
    //    commits first, re-checks target + non-secure state, and drops cleanly.
    tap_key(&mut rt, 3, "composer", 0.4);
    assert!(!rt.has_secure_focus());
    assert!(rt.core().accepts_commit_content());
    rt.update(|s, _| {
        s.composer.focused = false;
        s.password.focused = true;
    });
    assert!(
        !rt.has_secure_focus() && rt.core().accepts_commit_content(),
        "model focus change must still be uncommitted before dispatch_commit_content"
    );
    assert!(!dispatch_commit_content(
        &mut rt,
        "image/gif",
        sample_gif(),
        Some("https://tenor.com/view/blocked")
    ));
    assert!(rt.has_secure_focus());
    assert!(rt.state.password_received.is_empty());
    assert!(rt.state.composer_received.is_empty());
    assert!(rt.state.root_received.is_empty());

    // 3. Pending blur before delivery drops without leaking to root on_paste_content.
    tap_key(&mut rt, 4, "composer", 0.6);
    assert!(rt.core().accepts_commit_content());
    rt.update(|_, tx| tx.blur());
    assert!(!dispatch_commit_content(
        &mut rt,
        "image/png",
        sample_png(),
        None
    ));
    assert!(rt.state.composer_received.is_empty());
    assert!(rt.state.root_received.is_empty());
}

#[test]
fn in_place_secure_transition_and_secure_ancestor_drop_commit_content() {
    #[derive(Default)]
    struct DynamicForm {
        first: TextEdit,
        second: TextEdit,
        in_secure_group: TextEdit,
        first_secure: bool,
        first_received: Vec<ClipboardContent>,
        second_received: Vec<ClipboardContent>,
        group_received: Vec<ClipboardContent>,
    }

    fn dynamic_view(s: &DynamicForm, _: &mut Cx<DynamicForm>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        let mut first = text_input(&s.first, st)
            .key("first")
            .size(280.0, 40.0)
            .on_edit(|st: &mut DynamicForm| &mut st.first)
            .on_input_paste(|st: &mut DynamicForm, content, _| {
                st.first_received.push(content.clone());
                true
            });
        if s.first_secure {
            first = first.secure();
        }
        col()
            .size(360.0, 300.0)
            .child(first)
            .child(
                text_input(&s.second, st)
                    .key("second")
                    .size(280.0, 40.0)
                    .on_edit(|st: &mut DynamicForm| &mut st.second)
                    .on_input_paste(|st: &mut DynamicForm, content, _| {
                        st.second_received.push(content.clone());
                        true
                    }),
            )
            .child(
                col().secure().child(
                    text_input(&s.in_secure_group, st)
                        .key("in_secure_group")
                        .size(280.0, 40.0)
                        .on_edit(|st: &mut DynamicForm| &mut st.in_secure_group)
                        .on_input_paste(|st: &mut DynamicForm, content, _| {
                            st.group_received.push(content.clone());
                            true
                        }),
                ),
            )
    }

    let mut rt = Runtime::new(
        DynamicForm::default(),
        dynamic_view,
        (360.0, 300.0),
        Env::new(true, 3.0),
    );
    rt.frame(0.0);

    // 1. Pending focus transition from one non-secure field to another non-secure field with
    //    on_input_paste drops rather than delivering to the wrong field.
    tap_key(&mut rt, 1, "first", 0.0);
    let (second_x, second_y) = rt.find("second").expect("missing second");
    rt.touch(2, TouchPhase::Started, second_x, second_y, 0.2);
    rt.touch(2, TouchPhase::Ended, second_x, second_y, 0.24);
    assert!(!dispatch_commit_content(
        &mut rt,
        "image/png",
        sample_png(),
        None
    ));
    assert!(rt.state.first_received.is_empty());
    assert!(rt.state.second_received.is_empty());

    // 2. Pending in-place flip turning the SAME focused key ("first") into a secure field before
    //    delivery still drops cleanly even though the target path did not change.
    tap_key(&mut rt, 3, "first", 0.4);
    assert!(!rt.has_secure_focus());
    assert!(rt.core().accepts_commit_content());
    rt.update(|s, _| s.first_secure = true);
    assert!(
        !rt.has_secure_focus() && rt.core().accepts_commit_content(),
        "in-place secure toggle must still be pending before dispatch_commit_content"
    );
    assert!(!dispatch_commit_content(
        &mut rt,
        "image/png",
        sample_png(),
        None
    ));
    assert!(rt.has_secure_focus());
    assert!(rt.state.first_received.is_empty());

    // 3. A field nested inside a `.secure()` ancestor never advertises or accepts commitContent.
    tap_key(&mut rt, 4, "in_secure_group", 0.6);
    assert!(!rt.core().accepts_commit_content());
    assert!(
        !active_editor_config(rt.core())
            .expect("editor config")
            .accepts_content
    );
    assert!(!dispatch_commit_content(
        &mut rt,
        "image/png",
        sample_png(),
        None
    ));
    assert!(rt.state.group_received.is_empty());
}
