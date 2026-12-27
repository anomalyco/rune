//! `{{name}}` placeholders: whitespace inside the braces is ignored, and a name with no argument
//! renders as nothing.

use core::fmt::{Display, Write};

/// One piece of a template: literal text or a placeholder's name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part<'a> {
    Text(&'a str),
    Arg(&'a str),
}

/// The template's literal runs and placeholders in order, borrowed from it, for templates whose
/// arguments render as their own elements (a bold name, a key chip).
pub fn parts(template: &str) -> impl Iterator<Item = Part<'_>> {
    let mut rest = template;
    core::iter::from_fn(move || {
        let (start, arg, end) = match placeholder(rest) {
            Some((start, name, end)) => (start, Some(Part::Arg(name)), end),
            None => (!rest.is_empty()).then_some((rest.len(), None, rest.len()))?,
        };
        let lit = (start > 0).then_some(Part::Text(&rest[..start]));
        rest = &rest[end..];
        Some(lit.into_iter().chain(arg))
    })
    .flatten()
}

/// The template with each `{{name}}` replaced by its argument's `Display`.
pub fn render(template: &str, args: &[(&str, &dyn Display)]) -> String {
    render_with_fallback(template, args, None)
}

pub(crate) fn render_with_fallback<'a>(
    template: &str,
    args: &[(&'a str, &'a dyn Display)],
    fallback: Option<(&'a str, &'a dyn Display)>,
) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    for part in parts(template) {
        match part {
            Part::Text(text) => out.push_str(text),
            Part::Arg(k) => {
                if let Some((_, v)) = args.iter().copied().chain(fallback).find(|(n, _)| *n == k) {
                    write!(out, "{v}").expect("Display implementation returned an error");
                }
            }
        }
    }
    out
}

/// The next `{{ name }}` in `text`: its start, its trimmed name and the end just past `}}`.
fn placeholder(text: &str) -> Option<(usize, &str, usize)> {
    let mut from = 0;
    loop {
        let open = from + text[from..].find("{{")?;
        let inner = open + 2;
        let close = inner + text[inner..].find('}')?;
        if close > inner && text[close..].starts_with("}}") {
            return Some((open, text[inner..close].trim(), close + 2));
        }
        // Any `{{` starting inside `open..close` would hit the same `close` brace (since
        // `text[close]` is `'}'`, not `'{'`), so skip straight past it to stay linear.
        from = close + 1;
    }
}
