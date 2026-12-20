//! Zero-recursion pull-style XML tokenizer for SVG documents with bounded entity expansion.

use std::borrow::Cow;

use crate::limits::SvgError;

use super::entity::{
    EntityTable, MAX_ENTITY_DEPTH, MAX_ENTITY_REFS_PER_SITE, decode_xml_text, find_bytes,
    is_name_byte, parse_markup_entity_ref, scan_doctype, skip_ws,
};

/// A raw XML attribute parsed from an opening tag, borrowing from the input when unescaped.
#[derive(Clone, Debug)]
pub(crate) struct RawAttr<'a> {
    pub(crate) prefix: &'a str,
    pub(crate) local: &'a str,
    pub(crate) value: Cow<'a, str>,
}

/// Tokens yielded iteratively by [`XmlScanner`].
pub(crate) enum XmlToken<'a> {
    /// Opening (or self-closing) tag; raw attributes are written into the scratch buffer passed
    /// to [`XmlScanner::next_token`].
    OpenTag {
        prefix: &'a str,
        local: &'a str,
        self_closing: bool,
    },
    CloseTag {
        prefix: &'a str,
        local: &'a str,
    },
    Text(Cow<'a, str>),
}

/// Iterative pull tokenizer with explicit entity expansion frame stack (zero call-stack recursion).
pub(crate) struct XmlScanner<'a> {
    frames: Vec<(&'a [u8], usize)>,
    entities: EntityTable<'a>,
    max_bytes: usize,
    expanded_bytes: usize,
    entity_refs_at_site: usize,
}

impl<'a> XmlScanner<'a> {
    /// Creates a scanner over `input` (callers strip any single leading UTF-8 BOM first).
    pub(crate) fn new(input: &'a str, max_bytes: usize) -> Self {
        Self {
            frames: vec![(input.as_bytes(), 0)],
            entities: EntityTable::default(),
            max_bytes,
            expanded_bytes: 0,
            entity_refs_at_site: 0,
        }
    }

    /// Returns the next XML token, or `Ok(None)` at EOF.
    ///
    /// For [`XmlToken::OpenTag`], clears and populates `raw_attrs` in place so callers reuse one
    /// scratch buffer across tags.
    pub(crate) fn next_token(
        &mut self,
        raw_attrs: &mut Vec<RawAttr<'a>>,
    ) -> Result<Option<XmlToken<'a>>, SvgError> {
        loop {
            let Some((src, mut pos)) = self.frames.pop() else {
                return Ok(None);
            };
            if self.frames.is_empty() {
                self.entity_refs_at_site = 0;
            }
            if pos >= src.len() {
                continue;
            }

            if src[pos] == b'<' {
                if src[pos..].starts_with(b"<!--") {
                    let Some(end) = find_bytes(&src[pos + 4..], b"-->") else {
                        return Err(SvgError::new("SVG: unterminated XML comment"));
                    };
                    self.frames.push((src, pos + 4 + end + 3));
                    continue;
                }
                if src[pos..].starts_with(b"<![CDATA[") {
                    let start = pos + 9;
                    let Some(end) = find_bytes(&src[start..], b"]]>") else {
                        return Err(SvgError::new("SVG: unterminated CDATA section"));
                    };
                    let text = std::str::from_utf8(&src[start..start + end])
                        .map_err(|_| SvgError::new("SVG is not UTF-8"))?;
                    self.frames.push((src, start + end + 3));
                    return Ok(Some(XmlToken::Text(Cow::Borrowed(text))));
                }
                if src[pos..].starts_with(b"<?") {
                    let Some(end) = find_bytes(&src[pos + 2..], b"?>") else {
                        return Err(SvgError::new("SVG: unterminated processing instruction"));
                    };
                    self.frames.push((src, pos + 2 + end + 2));
                    continue;
                }
                if src[pos..].starts_with(b"<!DOCTYPE") && self.frames.is_empty() {
                    let next = scan_doctype(src, pos + 9, &mut self.entities)?;
                    self.frames.push((src, next));
                    continue;
                }
                if src[pos..].starts_with(b"<!") {
                    let Some(end) = src[pos + 2..].iter().position(|&c| c == b'>') else {
                        return Err(SvgError::new("SVG: unterminated XML declaration"));
                    };
                    self.frames.push((src, pos + 2 + end + 1));
                    continue;
                }
                if src[pos..].starts_with(b"</") {
                    let (prefix, local, next) = parse_close_tag(src, pos + 2)?;
                    self.frames.push((src, next));
                    return Ok(Some(XmlToken::CloseTag { prefix, local }));
                }
                let (prefix, local, self_closing, next) = parse_open_tag(
                    src,
                    pos + 1,
                    &self.entities,
                    self.max_bytes,
                    &mut self.expanded_bytes,
                    raw_attrs,
                )?;
                self.frames.push((src, next));
                return Ok(Some(XmlToken::OpenTag {
                    prefix,
                    local,
                    self_closing,
                }));
            }

            // Text content (may contain `&entity;` that expands into markup if defined in DTD!).
            let start = pos;
            while pos < src.len() && src[pos] != b'<' {
                if src[pos] == b'&' && !self.entities.is_empty() {
                    if let Some((name, after)) = parse_markup_entity_ref(src, pos)?
                        && let Some(val) = self.entities.get(name)
                    {
                        if self.frames.len() >= MAX_ENTITY_DEPTH
                            || self.entity_refs_at_site >= MAX_ENTITY_REFS_PER_SITE
                        {
                            return Err(SvgError::new(
                                "SVG exceeds maximum entity expansion depth",
                            ));
                        }
                        self.expanded_bytes = self.expanded_bytes.saturating_add(val.len());
                        if self.expanded_bytes > self.max_bytes {
                            return Err(SvgError::new(
                                "SVG exceeds maximum expanded byte budget",
                            ));
                        }
                        self.entity_refs_at_site += 1;
                        self.frames.push((src, after));
                        self.frames.push((val, 0));
                        if pos > start {
                            let chunk = std::str::from_utf8(&src[start..pos])
                                .map_err(|_| SvgError::new("SVG is not UTF-8"))?;
                            let decoded = decode_text_cow(
                                chunk,
                                &self.entities,
                                self.max_bytes,
                                &mut self.expanded_bytes,
                            )?;
                            return Ok(Some(XmlToken::Text(decoded)));
                        }
                        // Restart loop from expanded entity frame.
                        pos = start;
                        break;
                    }
                }
                pos += 1;
            }
            if pos == start {
                continue;
            }
            let raw = std::str::from_utf8(&src[start..pos])
                .map_err(|_| SvgError::new("SVG is not UTF-8"))?;
            self.frames.push((src, pos));
            let decoded = decode_text_cow(
                raw,
                &self.entities,
                self.max_bytes,
                &mut self.expanded_bytes,
            )?;
            return Ok(Some(XmlToken::Text(decoded)));
        }
    }
}

fn decode_text_cow<'a>(
    raw: &'a str,
    entities: &EntityTable<'_>,
    max_bytes: usize,
    expanded_bytes: &mut usize,
) -> Result<Cow<'a, str>, SvgError> {
    if !raw.as_bytes().contains(&b'&') {
        return Ok(Cow::Borrowed(raw));
    }
    decode_xml_text(raw, entities, max_bytes, expanded_bytes).map(Cow::Owned)
}

fn split_qname(qname: &str) -> (&str, &str) {
    qname.split_once(':').unwrap_or(("", qname))
}

fn parse_close_tag(src: &[u8], mut pos: usize) -> Result<(&str, &str, usize), SvgError> {
    pos = skip_ws(src, pos);
    let name_start = pos;
    while pos < src.len() && is_name_byte(src[pos]) {
        pos += 1;
    }
    if pos == name_start {
        return Err(SvgError::new("SVG: malformed closing tag"));
    }
    let qname =
        std::str::from_utf8(&src[name_start..pos]).map_err(|_| SvgError::new("SVG is not UTF-8"))?;
    pos = skip_ws(src, pos);
    if src.get(pos) != Some(&b'>') {
        return Err(SvgError::new("SVG: malformed closing tag"));
    }
    let (prefix, local) = split_qname(qname);
    Ok((prefix, local, pos + 1))
}

fn parse_open_tag<'a>(
    src: &'a [u8],
    mut pos: usize,
    entities: &EntityTable<'_>,
    max_bytes: usize,
    expanded_bytes: &mut usize,
    attrs: &mut Vec<RawAttr<'a>>,
) -> Result<(&'a str, &'a str, bool, usize), SvgError> {
    attrs.clear();
    let name_start = pos;
    while pos < src.len() && is_name_byte(src[pos]) {
        pos += 1;
    }
    if pos == name_start {
        return Err(SvgError::new("SVG: malformed opening tag"));
    }
    let qname =
        std::str::from_utf8(&src[name_start..pos]).map_err(|_| SvgError::new("SVG is not UTF-8"))?;
    let (prefix, local) = split_qname(qname);

    loop {
        pos = skip_ws(src, pos);
        if pos >= src.len() {
            return Err(SvgError::new("SVG: unterminated opening tag"));
        }
        if src[pos] == b'>' {
            return Ok((prefix, local, false, pos + 1));
        }
        if src[pos..].starts_with(b"/>") {
            return Ok((prefix, local, true, pos + 2));
        }
        let attr_start = pos;
        while pos < src.len() && is_name_byte(src[pos]) {
            pos += 1;
        }
        if pos == attr_start {
            return Err(SvgError::new("SVG: malformed attribute name"));
        }
        let attr_qname = std::str::from_utf8(&src[attr_start..pos])
            .map_err(|_| SvgError::new("SVG is not UTF-8"))?;
        pos = skip_ws(src, pos);
        if src.get(pos) != Some(&b'=') {
            return Err(SvgError::new("SVG: expected '=' after attribute name"));
        }
        pos = skip_ws(src, pos + 1);
        let Some(&quote) = src.get(pos).filter(|&&c| c == b'"' || c == b'\'') else {
            return Err(SvgError::new("SVG: expected quoted attribute value"));
        };
        pos += 1;
        let val_start = pos;
        while pos < src.len() && src[pos] != quote {
            pos += 1;
        }
        if pos >= src.len() {
            return Err(SvgError::new("SVG: unterminated attribute value"));
        }
        let raw_val = std::str::from_utf8(&src[val_start..pos])
            .map_err(|_| SvgError::new("SVG is not UTF-8"))?;
        pos += 1;
        let decoded = decode_text_cow(raw_val, entities, max_bytes, expanded_bytes)?;
        let (ap, al) = split_qname(attr_qname);
        attrs.push(RawAttr {
            prefix: ap,
            local: al,
            value: decoded,
        });
    }
}