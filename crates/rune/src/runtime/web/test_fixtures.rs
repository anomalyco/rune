//! Links the accessibility mirror and the static HTML export must both sanitize.

use crate::El;

/// Row keys (and labels) with hrefs a sanitizer refuses.
pub(super) const BAD_URLS: [(&str, &str); 9] = [
    ("bad-js", "javascript:alert(1)"),
    ("bad-js-case", "JaVaScRiPt:alert(1)"),
    ("bad-js-ws", "  \tjavascript:alert(1)"),
    ("bad-js-ctrl", "\x01javascript:alert(1)"),
    ("bad-data", "data:text/html,<script>alert(1)</script>"),
    ("bad-data-b64", "DaTa:text/plain;base64,SGk="),
    ("bad-vbs", "VbScript:msgbox(1)"),
    ("bad-proto", "//evil.example/x"),
    ("bad-ctrl-rel", "\x00/docs"),
];

/// Row keys (and labels) with hrefs a sanitizer keeps, trimmed and with a lowercased scheme.
pub(super) const GOOD_URLS: [(&str, &str); 6] = [
    ("good-http", "http://example.com/a"),
    ("good-https", "  HTTPS://example.com/b  "),
    ("good-mail", "MAILTO:a@example.com"),
    ("good-abs", "/docs"),
    ("good-frag", "#install"),
    ("good-rel", "notes/42"),
];

/// `root` with one linked row per `BAD_URLS` and then `GOOD_URLS` entry, keyed and labelled by
/// its key.
pub(super) fn link_rows(mut root: El) -> El {
    for (k, u) in BAD_URLS.into_iter().chain(GOOD_URLS) {
        root = root.child(crate::row().key(k).href(u).child(crate::text(k).font(crate::tok::type_::BODY)));
    }
    root
}

/// `"a b c d e f"`, keyed `inline-bad`, with a refused inline link on each letter.
pub(super) fn inline_bad() -> El {
    crate::rich("a b c d e f", vec![]).key("inline-bad").font(crate::tok::type_::BODY)
        .link(crate::Link::new(0..1, "javascript:alert(1)"))
        .link(crate::Link::new(2..3, "data:text/html,hi"))
        .link(crate::Link::new(4..5, "VbScript:1"))
        .link(crate::Link::new(6..7, " \tJaVaScRiPt:1"))
        .link(crate::Link::new(8..9, "\x01javascript:1"))
        .link(crate::Link::new(10..11, "//evil.example/x"))
}

/// `"one two three four five"`, keyed `inline-good`, with a kept inline link on each word.
pub(super) fn inline_good() -> El {
    crate::rich("one two three four five", vec![]).key("inline-good").font(crate::tok::type_::BODY)
        .link(crate::Link::new(0..3, "http://example.com/1"))
        .link(crate::Link::new(4..7, "HTTPS://example.com/2"))
        .link(crate::Link::new(8..13, "mailto:a@example.com"))
        .link(crate::Link::new(14..18, "/guide"))
        .link(crate::Link::new(19..23, "#top"))
}
