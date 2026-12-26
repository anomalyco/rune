use super::fetch::{FetchMethod, FetchRequest};
use super::protocol::{
    ByteRange, ContentRange, ResourceValidators, ValidatedRangeBody, infer_mime_and_ext,
    parse_retry_after_secs, validate_range_response,
};
use super::url::{MAX_VALIDATOR_HEADER_BYTES, UrlPolicy, ValidatedUrl};
use super::RemoteError;
use std::time::Duration;

#[test]
fn byte_range_format_parse_and_bounds() {
    let range = ByteRange::from_offset_len(1024, 512).unwrap();
    assert_eq!(range.start(), 1024);
    assert_eq!(range.end(), 1535);
    assert_eq!(range.end_exclusive(), 1536);
    assert_eq!(range.len(), 512);
    assert!(!range.is_empty());
    assert_eq!(range.to_header_value(), "bytes=1024-1535");
    assert_eq!(ByteRange::parse_header_value("bytes=1024-1535").unwrap(), range);

    assert!(ByteRange::new(10, 5).is_err());
    assert!(ByteRange::new(0, u64::MAX).is_err());
    assert!(ByteRange::from_offset_len(0, 0).is_err());
    assert!(ByteRange::from_offset_len(u64::MAX, 2).is_err());
    assert!(ByteRange::parse_header_value("items=0-10").is_err());
}

#[test]
fn content_range_strict_parsing() {
    assert_eq!(
        ContentRange::parse("bytes 0-1023/4096").unwrap(),
        ContentRange::Bytes { start: 0, end: 1023, total: Some(4096) }
    );
    assert_eq!(
        ContentRange::parse("BYTES 100-199/*").unwrap(),
        ContentRange::Bytes { start: 100, end: 199, total: None }
    );
    assert_eq!(
        ContentRange::parse("bytes */4096").unwrap(),
        ContentRange::Unsatisfied { total: 4096 }
    );

    for bad in [
        "",
        "items 0-10/20",
        "bytes 10-5/20",
        "bytes 0-20/20",
        "bytes 0-10/0",
        "bytes 0-10/20 extra",
        "bytes -10/20",
        "bytes abc-def/20",
    ] {
        assert!(ContentRange::parse(bad).is_err(), "expected '{bad}' to fail");
    }
}

#[test]
fn validators_handle_strong_vs_weak_etag_and_detect_mutation() {
    let headers_strong = vec![
        ("ETag".into(), "\"sha256-v1\"".into()),
        ("Last-Modified".into(), "Wed, 21 Oct 2025 07:28:00 GMT".into()),
        ("Accept-Ranges".into(), "bytes".into()),
    ];
    let mut pinned = ResourceValidators::from_headers(&headers_strong);
    assert!(pinned.is_strong_etag());
    assert_eq!(pinned.if_range_value(), Some("\"sha256-v1\""));
    assert_eq!(pinned.accept_ranges_bytes, Some(true));

    // Identical validator merges cleanly.
    pinned.verify_and_merge(&ResourceValidators::from_headers(&headers_strong)).unwrap();

    // Mutated ETag triggers ValidatorMismatch.
    let headers_v2 = vec![("ETag".into(), "\"sha256-v2\"".into())];
    assert!(matches!(
        pinned.verify_and_merge(&ResourceValidators::from_headers(&headers_v2)),
        Err(RemoteError::ValidatorMismatch { .. })
    ));

    // Weak ETag must not be emitted in If-Range; falls back to Last-Modified.
    let weak_headers = vec![
        ("ETag".into(), "W/\"weak-1\"".into()),
        ("Last-Modified".into(), "Wed, 21 Oct 2025 07:28:00 GMT".into()),
    ];
    let weak = ResourceValidators::from_headers(&weak_headers);
    assert!(!weak.is_strong_etag());
    assert_eq!(weak.if_range_value(), Some("Wed, 21 Oct 2025 07:28:00 GMT"));
}

#[test]
fn validates_206_partial_truncated_200_and_416_responses() {
    let req = ByteRange::new(0, 99).unwrap();

    // Clean 206.
    let headers_206 = vec![("Content-Range".into(), "bytes 0-99/1000".into())];
    let (body, _) =
        validate_range_response(206, &headers_206, vec![7u8; 100], req, Some(1000), 4096, 8192, true)
            .unwrap();
    assert_eq!(
        body,
        ValidatedRangeBody::Partial {
            start: 0,
            bytes: vec![7u8; 100],
            total_len: Some(1000),
            truncated: false,
        }
    );

    // Truncated 206 (connection cut at 40 bytes).
    let (trunc, _) =
        validate_range_response(206, &headers_206, vec![7u8; 40], req, Some(1000), 4096, 8192, true)
            .unwrap();
    assert!(matches!(trunc, ValidatedRangeBody::Partial { truncated: true, .. }));

    // Oversized 206 body > Content-Range length rejected.
    assert!(matches!(
        validate_range_response(206, &headers_206, vec![7u8; 101], req, Some(1000), 4096, 8192, true),
        Err(RemoteError::InvalidRange(_))
    ));

    // Wrong start offset rejected.
    let wrong_start = vec![("Content-Range".into(), "bytes 10-99/1000".into())];
    assert!(matches!(
        validate_range_response(206, &wrong_start, vec![7u8; 90], req, Some(1000), 4096, 8192, true),
        Err(RemoteError::InvalidRange(_))
    ));

    // Total size drift rejected.
    assert!(matches!(
        validate_range_response(206, &headers_206, vec![7u8; 100], req, Some(999), 4096, 8192, true),
        Err(RemoteError::SizeMismatch { expected: 999, actual: 1000 })
    ));

    // 200 OK within cap accepted when require_range_support=false.
    let headers_200 = vec![("Content-Length".into(), "200".into())];
    let (full, _) = validate_range_response(
        200,
        &headers_200,
        vec![3u8; 200],
        req,
        Some(200),
        4096,
        1024,
        false,
    )
    .unwrap();
    assert!(matches!(full, ValidatedRangeBody::Full { .. }));

    // 200 OK exceeding max_full_response_bytes rejected without allocating more.
    let huge_headers = vec![("Content-Length".into(), "50000000".into())];
    assert!(matches!(
        validate_range_response(200, &huge_headers, vec![0u8; 16], req, None, 4096, 1024, false),
        Err(RemoteError::PayloadTooLarge { actual: 50_000_000, limit: 1024 })
    ));

    // 200 OK rejected when require_range_support=true.
    assert!(matches!(
        validate_range_response(200, &headers_200, vec![3u8; 200], req, Some(200), 4096, 1024, true),
        Err(RemoteError::RangeUnsupported(_))
    ));

    // 416 Range Not Satisfiable parses total length.
    let headers_416 = vec![("Content-Range".into(), "bytes */512".into())];
    let (unsat, _) =
        validate_range_response(416, &headers_416, Vec::new(), req, Some(512), 4096, 8192, false)
            .unwrap();
    assert_eq!(unsat, ValidatedRangeBody::Unsatisfiable { total_len: Some(512) });
}

#[test]
fn retry_after_clamping_and_mime_inference() {
    assert_eq!(
        parse_retry_after_secs("3", Duration::from_secs(15)),
        Some(Duration::from_secs(3))
    );
    assert_eq!(
        parse_retry_after_secs("999999", Duration::from_secs(15)),
        Some(Duration::from_secs(15))
    );
    assert_eq!(parse_retry_after_secs("-5", Duration::from_secs(15)), None);
    assert_eq!(parse_retry_after_secs("Wed, 21 Oct 2025", Duration::from_secs(15)), None);

    assert_eq!(
        infer_mime_and_ext(None, None, Some("video/quicktime; charset=binary"), "/a/b"),
        ("video/quicktime".into(), "mov".into())
    );
    assert_eq!(
        infer_mime_and_ext(None, None, None, "/media/track.m4a"),
        ("audio/mp4".into(), "m4a".into())
    );
    assert_eq!(
        infer_mime_and_ext(Some("audio/ogg"), Some(".OGG"), None, "/blob/hash"),
        ("audio/ogg".into(), "ogg".into())
    );
}

#[test]
fn validators_and_if_range_reject_control_bytes_and_oversized_values() {
    let oversized = format!("\"{}\"", "a".repeat(MAX_VALIDATOR_HEADER_BYTES));
    assert!(oversized.len() > MAX_VALIDATOR_HEADER_BYTES);

    for bad in [
        "\"v1\"\r\nX-Injected: pwn",
        "\"v1\"\nX-Injected: pwn",
        "\"v1\"\r\n",
        "\"v1\"\0",
        "\"v1\"\x7f",
        "\"v1\"\x01",
        "\"v1\"\x0b",
        oversized.as_str(),
    ] {
        let headers = vec![
            ("ETag".into(), bad.to_owned()),
            ("Last-Modified".into(), bad.to_owned()),
        ];
        let parsed = ResourceValidators::from_headers(&headers);
        assert_eq!(parsed.etag, None, "expected malformed ETag {bad:?} to be rejected");
        assert_eq!(
            parsed.last_modified, None,
            "expected malformed Last-Modified {bad:?} to be rejected"
        );
        assert_eq!(parsed.if_range_value(), None);

        // Even a manually populated ResourceValidators struct must refuse to emit unsafe values.
        let manual = ResourceValidators {
            etag: Some(bad.to_owned()),
            last_modified: Some("Wed, 21 Oct 2025 07:28:00 GMT".into()),
            accept_ranges_bytes: Some(true),
        };
        assert!(!manual.is_strong_etag());
        assert_eq!(manual.if_range_value(), Some("Wed, 21 Oct 2025 07:28:00 GMT"));

        // FetchRequest::to_http_headers must never emit an unsafe If-Range value.
        let url =
            ValidatedUrl::parse("https://cdn.example.com/clip.mp4", &UrlPolicy::strict()).unwrap();
        let req = FetchRequest {
            method: FetchMethod::Get,
            url,
            range: Some(ByteRange::new(0, 1023).unwrap()),
            headers: Vec::new(),
            if_range: Some(bad.to_owned()),
            timeout: Duration::from_secs(5),
            max_body_bytes: 1024,
        };
        assert_eq!(
            req.to_http_headers(),
            vec![("Range".to_owned(), "bytes=0-1023".to_owned())],
            "expected unsafe If-Range {bad:?} to be omitted"
        );
    }

    // Exact ceiling and HTAB remain accepted.
    let at_limit = format!("\"{}\"", "x".repeat(MAX_VALIDATOR_HEADER_BYTES - 2));
    assert_eq!(at_limit.len(), MAX_VALIDATOR_HEADER_BYTES);
    let ok_headers = vec![("ETag".into(), format!(" \t{at_limit}\t "))];
    let parsed_ok = ResourceValidators::from_headers(&ok_headers);
    assert_eq!(parsed_ok.etag.as_deref(), Some(at_limit.as_str()));
    assert_eq!(parsed_ok.if_range_value(), Some(at_limit.as_str()));

    let url =
        ValidatedUrl::parse("https://cdn.example.com/clip.mp4", &UrlPolicy::strict()).unwrap();
    let req_ok = FetchRequest {
        method: FetchMethod::Get,
        url,
        range: Some(ByteRange::new(0, 1023).unwrap()),
        headers: Vec::new(),
        if_range: Some("\"v1\"".into()),
        timeout: Duration::from_secs(5),
        max_body_bytes: 1024,
    };
    assert_eq!(
        req_ok.to_http_headers(),
        vec![
            ("Range".to_owned(), "bytes=0-1023".to_owned()),
            ("If-Range".to_owned(), "\"v1\"".to_owned()),
        ]
    );
}
