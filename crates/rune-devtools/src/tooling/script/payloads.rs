//! Structured payload parsers for `--script` and `--inspect-socket` input events: clipboard/paste
//! content (including custom MIME `"formats"`), `NSServices`, share payloads, accessibility
//! preference patches, and system text scale.

use rune_json::Value;

use crate::tooling::PreferPrefs;

/// Parses `{"clipboard": <string|object>}` shorthand payloads, honoring `allow_file_io`.
#[doc(hidden)] pub fn parse_clipboard_payload(
    spec: &Value,
    allow_file_io: bool,
) -> Result<rune_transfer::clipboard::ClipboardContent, String> {
    if let Some(text) = spec.as_str() {
        return Ok(rune_transfer::clipboard::ClipboardContent::new(text));
    }
    if spec.is_object() {
        return paste_content(spec, allow_file_io);
    }
    Err("clipboard must be a string or a JSON object".into())
}

/// `{"text": …, "html": …, "rtf": …, "png": "path/to/image.png", "formats": {...}}`, each
/// optional, as another app's clipboard would hold. When `allow_file_io` is false (used by
/// `--inspect-socket` parsing), `png` file paths are refused without touching the filesystem.
#[doc(hidden)] pub fn paste_content(
    e: &Value,
    allow_file_io: bool,
) -> Result<rune_transfer::clipboard::ClipboardContent, String> {
    let mut content = rune_transfer::clipboard::ClipboardContent::new(e["text"].as_str().unwrap_or(""));
    if let Some(html) = e["html"].as_str() {
        content = content.with_html(html);
    }
    if let Some(rtf) = e["rtf"].as_str() {
        content = content.with_rtf(rtf);
    }
    if let Some(png_val) = e.get("png")
        && !png_val.is_null()
    {
        if !allow_file_io {
            return Err(
                "paste \"png\" file paths are not allowed during --inspect-socket input parsing"
                    .into(),
            );
        }
        let Some(path) = png_val.as_str() else {
            return Err("paste \"png\" must be a file path string".into());
        };
        let bytes = read_bounded_paste_png(path)?;
        let image = rune_transfer::clipboard::ClipboardImage::from_png(bytes).ok_or_else(|| {
            format!("paste png {path}: not a PNG, or over clipboard::MAX_IMAGE_BYTES")
        })?;
        content = content.with_image(image);
    }
    if let Some(formats_val) = e.get("formats")
        && !formats_val.is_null()
    {
        let Some(map) = formats_val.as_object() else {
            return Err(
                "paste \"formats\" must be a JSON object mapping MIME types to UTF-8 strings, byte arrays, or {\"text\"|\"bytes\"} objects"
                    .into(),
            );
        };
        for (mime, value) in map {
            if !rune_transfer::clipboard::is_valid_mime(mime) {
                return Err(format!("paste format MIME {mime:?} is invalid"));
            }
            let bytes = parse_format_bytes(mime, value)?;
            content = content.with_type(mime.as_str(), bytes);
        }
    }
    Ok(content)
}

fn parse_format_bytes(mime: &str, value: &Value) -> Result<Vec<u8>, String> {
    let max = rune_transfer::clipboard::MAX_FORMAT_BYTES;
    match value {
        Value::String(text) => {
            if text.len() > max {
                return Err(format!(
                    "paste format {mime:?} exceeds clipboard::MAX_FORMAT_BYTES ({max} bytes)"
                ));
            }
            Ok(text.as_bytes().to_vec())
        }
        Value::Array(arr) => parse_byte_array(mime, arr, max),
        Value::Object(obj) => {
            for (key, _) in obj {
                if !matches!(key.as_str(), "text" | "bytes") {
                    return Err(format!(
                        "unknown key {key:?} in paste format {mime:?}; expected \"text\" or \"bytes\""
                    ));
                }
            }
            match (value.get("text"), value.get("bytes")) {
                (Some(_), Some(_)) => Err(format!(
                    "paste format {mime:?} cannot set both \"text\" and \"bytes\""
                )),
                (Some(Value::String(text)), None) => {
                    if text.len() > max {
                        return Err(format!(
                            "paste format {mime:?} exceeds clipboard::MAX_FORMAT_BYTES ({max} bytes)"
                        ));
                    }
                    Ok(text.as_bytes().to_vec())
                }
                (Some(_), None) => Err(format!("paste format {mime:?} \"text\" must be a string")),
                (None, Some(Value::Array(arr))) => parse_byte_array(mime, arr, max),
                (None, Some(_)) => Err(format!(
                    "paste format {mime:?} \"bytes\" must be an array of byte integers 0..=255"
                )),
                (None, None) => Err(format!(
                    "paste format {mime:?} object must set \"text\" or \"bytes\""
                )),
            }
        }
        _ => Err(format!(
            "paste format {mime:?} must be a UTF-8 string, byte array, or {{\"text\"|\"bytes\"}} object"
        )),
    }
}

fn parse_byte_array(mime: &str, arr: &[Value], max: usize) -> Result<Vec<u8>, String> {
    if arr.len() > max {
        return Err(format!(
            "paste format {mime:?} exceeds clipboard::MAX_FORMAT_BYTES ({max} bytes)"
        ));
    }
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(byte) = entry.as_u64().and_then(|n| u8::try_from(n).ok()) else {
            return Err(format!(
                "paste format {mime:?} byte entries must be integers 0..=255"
            ));
        };
        out.push(byte);
    }
    Ok(out)
}

fn read_bounded_paste_png(path: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let max = rune_transfer::clipboard::MAX_IMAGE_BYTES;
    let file = std::fs::File::open(path).map_err(|err| format!("paste png {path}: {err}"))?;
    let mut buf = Vec::new();
    file.take((max as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|err| format!("paste png {path}: {err}"))?;
    if buf.len() > max {
        return Err(format!(
            "paste png {path}: over clipboard::MAX_IMAGE_BYTES ({max} bytes)"
        ));
    }
    Ok(buf)
}

#[doc(hidden)] pub fn parse_service(spec: &Value) -> Result<(String, crate::ServiceInput), String> {
    if !spec.is_object() {
        return Err("service must be a JSON object with \"message\"".to_owned());
    }
    let message = spec
        .get("message")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "service needs a non-empty \"message\" string".to_owned())?
        .to_owned();
    let opt_str = |key: &str| -> Result<Option<String>, String> {
        match spec.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(["service.", key, " must be a string"].concat()),
        }
    };
    let opt_str_vec = |key: &str| -> Result<Vec<String>, String> {
        match spec.get(key) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(arr)) => arr
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| ["service.", key, " entries must be strings"].concat())
                })
                .collect(),
            Some(_) => Err(["service.", key, " must be an array of strings"].concat()),
        }
    };
    let image = match spec.get("image") {
        None | Some(Value::Null) => None,
        Some(Value::Array(arr)) => Some(
            arr.iter()
                .map(|v| {
                    v.as_u64()
                        .and_then(|n| u8::try_from(n).ok())
                        .ok_or_else(|| {
                            "service.image entries must be byte integers 0..=255".to_owned()
                        })
                })
                .collect::<Result<Vec<u8>, _>>()?,
        ),
        Some(_) => return Err("service.image must be an array of byte integers".to_owned()),
    };
    let mut input = crate::ServiceInput::default();
    input.text = opt_str("text")?;
    input.urls = opt_str_vec("urls")?;
    input.files = opt_str_vec("files")?
        .into_iter()
        .map(std::path::PathBuf::from)
        .collect();
    input.image = image;
    input.user_data = opt_str("user_data")?;
    Ok((message, input))
}

#[doc(hidden)] pub fn parse_share(spec: &Value) -> Result<rune_host::app::shell_hooks::SharedContent, String> {
    if let Some(text) = spec.as_str() {
        if text.is_empty() {
            return Err("share text string must be non-empty".to_owned());
        }
        return Ok(rune_host::app::shell_hooks::SharedContent::new().with_text(text));
    }
    let obj = spec
        .as_object()
        .ok_or_else(|| "share must be a non-empty string or a JSON object".to_owned())?;
    for (key, _) in obj {
        if !matches!(key.as_str(), "text" | "subject" | "html" | "mime" | "files") {
            return Err(format!(
                "unknown share key {key:?}; expected text, subject, html, mime, or files"
            ));
        }
    }
    let opt_str = |key: &str| -> Result<Option<String>, String> {
        match spec.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok((!s.is_empty()).then(|| s.clone())),
            Some(_) => Err(["share.", key, " must be a string"].concat()),
        }
    };
    let mut files = Vec::new();
    match spec.get("files") {
        None | Some(Value::Null) => {}
        Some(Value::Array(arr)) => {
            for entry in arr {
                if let Some(path) = entry.as_str() {
                    if path.is_empty() {
                        return Err("share.files path entries must be non-empty strings".to_owned());
                    }
                    files.push(rune_el::file_dialog::FileHandle::from_path(path));
                } else if let Some(file_obj) = entry.as_object() {
                    for (fkey, _) in file_obj {
                        if !matches!(fkey.as_str(), "name" | "bytes" | "text" | "mime") {
                            return Err(format!("unknown share.files entry key {fkey:?}"));
                        }
                    }
                    let name = entry
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            "share.files object entries need a non-empty \"name\" string".to_owned()
                        })?;
                    let bytes = match (entry.get("bytes"), entry.get("text")) {
                        (Some(_), Some(_)) => {
                            return Err(
                                "share.files object entry cannot set both \"bytes\" and \"text\""
                                    .to_owned(),
                            );
                        }
                        (Some(Value::Array(raw)), None) => raw
                            .iter()
                            .map(|v| {
                                v.as_u64()
                                    .and_then(|n| u8::try_from(n).ok())
                                    .ok_or_else(|| {
                                        "share.files.bytes entries must be byte integers 0..=255"
                                            .to_owned()
                                    })
                            })
                            .collect::<Result<Vec<u8>, _>>()?,
                        (Some(_), None) => {
                            return Err("share.files.bytes must be an array of byte integers".to_owned());
                        }
                        (None, Some(Value::String(s))) => s.as_bytes().to_vec(),
                        (None, Some(_)) => {
                            return Err("share.files.text must be a string".to_owned());
                        }
                        (None, None) => Vec::new(),
                    };
                    let mut handle = rune_el::file_dialog::FileHandle::from_bytes(name, bytes);
                    match entry.get("mime") {
                        None | Some(Value::Null) => {}
                        Some(Value::String(mime)) => {
                            if !mime.is_empty() {
                                handle = handle.with_mime(mime.as_str());
                            }
                        }
                        Some(_) => return Err("share.files.mime must be a string".to_owned()),
                    }
                    files.push(handle);
                } else {
                    return Err(
                        "share.files entries must be path strings or {name, bytes|text, mime?} objects"
                            .to_owned(),
                    );
                }
            }
        }
        Some(_) => return Err("share.files must be an array".to_owned()),
    }
    let mut content = rune_host::app::shell_hooks::SharedContent::new();
    if let Some(text) = opt_str("text")? {
        content = content.with_text(text);
    }
    if let Some(subject) = opt_str("subject")? {
        content = content.with_subject(subject);
    }
    if let Some(html) = opt_str("html")? {
        content = content.with_html(html);
    }
    if let Some(mime) = opt_str("mime")? {
        content = content.with_mime(mime);
    }
    content = content.with_files(files);
    if content.is_empty() {
        return Err("share must include at least one of text, subject, html, or files".to_owned());
    }
    Ok(content)
}

#[doc(hidden)] pub fn parse_prefer_event(spec: &Value) -> Result<PreferPrefs, String> {
    let obj = spec.as_object().ok_or_else(|| {
        "prefer must be a JSON object with boolean keys reduce_motion, reduce_transparency, or increase_contrast".to_owned()
    })?;
    let mut prefs = PreferPrefs::default();
    for (key, value) in obj {
        let slot = match key.as_str() {
            "reduce_motion" => &mut prefs.reduce_motion,
            "reduce_transparency" => &mut prefs.reduce_transparency,
            "increase_contrast" => &mut prefs.increase_contrast,
            other => {
                return Err(format!(
                    "unknown prefer key {other:?}; expected reduce_motion, reduce_transparency, or increase_contrast"
                ));
            }
        };
        *slot = Some(
            value
                .as_bool()
                .ok_or_else(|| ["prefer.", key.as_str(), " must be a boolean"].concat())?,
        );
    }
    Ok(prefs)
}

#[doc(hidden)] pub fn parse_text_scale_event(spec: &Value) -> Result<f32, String> {
    let raw = spec
        .as_f64()
        .ok_or_else(|| "text_scale must be a finite number above 0".to_owned())?;
    if !raw.is_finite() || raw <= 0.0 {
        return Err(format!(
            "text_scale must be a finite number above 0: {raw}"
        ));
    }
    crate::platform::text_scale::sanitize(raw as f32)
        .ok_or_else(|| format!("text_scale must be a finite number above 0: {raw}"))
}

/// Parses optional W3C Pointer Events Level 3 telemetry fields on a `--script` pointer event or
/// coalesced `"samples"` entry, inheriting unspecified fields from `base`.
///
/// Recognized fields: `"pointer"` (`"mouse"`, `"pen"`, `"touch"`), `"pointer_id"` (`u64`),
/// `"pressure"`, `"tilt_x"`, `"tilt_y"`, `"twist"`, `"tangential_pressure"`, `"eraser"`, and
/// `"barrel"`. Returns `Ok(None)` when neither `e` nor `base` specifies any telemetry field so
/// ordinary mouse scripts keep emitting plain `Kind::Move`/`Down`/`Up` steps.
#[doc(hidden)] pub fn parse_pointer_telemetry(
    e: &Value,
    base: Option<rune_el::el::PointerTelemetry>,
) -> Result<Option<rune_el::el::PointerTelemetry>, String> {
    let opt_f32 = |key: &str| -> Result<Option<f32>, String> {
        match e.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_f64()
                .filter(|n| n.is_finite())
                .map(|n| Some(n as f32))
                .ok_or_else(|| format!("pointer \"{key}\" must be a finite number")),
        }
    };
    let opt_bool = |key: &str| -> Result<Option<bool>, String> {
        match e.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_bool()
                .map(Some)
                .ok_or_else(|| format!("pointer \"{key}\" must be a boolean")),
        }
    };
    let explicit_kind = match e.get("pointer") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_str() {
            Some("mouse") => Some(crate::PointerKind::Mouse),
            Some("pen") => Some(crate::PointerKind::Pen),
            Some("touch") => Some(crate::PointerKind::Touch),
            _ => return Err("pointer \"pointer\" must be \"mouse\", \"pen\", or \"touch\"".into()),
        },
    };
    let explicit_id = match e.get("pointer_id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .ok_or_else(|| "pointer \"pointer_id\" must be a non-negative integer".to_owned())?,
        ),
    };
    let pressure = opt_f32("pressure")?;
    let tilt_x = opt_f32("tilt_x")?;
    let tilt_y = opt_f32("tilt_y")?;
    let twist = opt_f32("twist")?;
    let tangential = opt_f32("tangential_pressure")?;
    let eraser = opt_bool("eraser")?;
    let barrel = opt_bool("barrel")?;

    let has_metrics = pressure.is_some()
        || tilt_x.is_some()
        || tilt_y.is_some()
        || twist.is_some()
        || tangential.is_some()
        || eraser.is_some()
        || barrel.is_some();
    if base.is_none() && explicit_kind.is_none() && explicit_id.is_none() && !has_metrics {
        return Ok(None);
    }

    let kind = explicit_kind
        .or_else(|| base.map(|b| b.kind))
        .unwrap_or(if has_metrics { crate::PointerKind::Pen } else { crate::PointerKind::Mouse });
    let id = explicit_id.or_else(|| base.map(|b| b.id)).unwrap_or(0);
    let metrics = if kind == crate::PointerKind::Mouse {
        None
    } else if has_metrics || base.and_then(|b| b.metrics).is_some() {
        let mut m = base.and_then(|b| b.metrics).unwrap_or_default();
        if let Some(p) = pressure {
            m = m.with_pressure(p);
        }
        if tilt_x.is_some() || tilt_y.is_some() {
            m = m.with_tilt(tilt_x.unwrap_or(m.tilt_x), tilt_y.unwrap_or(m.tilt_y));
        }
        if let Some(tw) = twist {
            m = m.with_twist(tw);
        }
        if let Some(tp) = tangential {
            m = m.with_tangential_pressure(tp);
        }
        if let Some(er) = eraser {
            m = m.with_eraser(er);
        }
        if let Some(ba) = barrel {
            m = m.with_barrel(ba);
        }
        Some(m)
    } else {
        None
    };
    Ok(Some(rune_el::el::PointerTelemetry { kind, id, metrics }.sanitized()))
}
