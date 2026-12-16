//! Opt-in `#[rune::split]` attribute macro for lazy WebAssembly code-splitting boundaries.
//!
//! Annotating a concrete-typed `async fn foo(args...) -> T` rewrites its return type to
//! `Result<T, rune::split::SplitError>`:
//! - Outside split WebAssembly builds (`not(all(target_arch = "wasm32", rune_wasm_split))`),
//!   calls dispatch through `rune::split::hook::dispatch`, which executes the body directly with
//!   zero allocation when no test hook is installed.
//! - Under split WebAssembly builds (`all(target_arch = "wasm32", rune_wasm_split)`), the macro
//!   emits a `.rune_split_points` custom-section entry (`<symbol>\t<logical_name>\n`), exports the
//!   concrete body entrypoint (`__rune_split_impl_<chunk>_<key>_<hash8>`), awaits
//!   `rune::split::loader::ensure_loaded(logical_name)`, and invokes the indirect split import.
//!
//! # Symbol uniqueness
//!
//! Each split entrypoint symbol is deterministically hashed from `(logical_name, symbol_key,
//! fn_name, canonical_type_signature)` without relying on source spans. Functions with the same
//! name in different logical chunks (`#[rune::split("chunk_a")]` vs `#[rune::split("chunk_b")]`)
//! or with different signatures never collide. If two modules place identically named, identically
//! typed functions into the **same** logical chunk, disambiguate them with
//! `#[rune::split("shared", symbol = "mod_a_open")]`; otherwise the linker fails with a duplicate
//! symbol error instead of silently overwriting either entrypoint.

#![forbid(unsafe_code)]

mod expand;
mod parse;
#[cfg(test)]
mod tests;
mod tokens;

use proc_macro::{Delimiter, Group, Ident, Literal, Punct, Spacing, Span, TokenStream, TokenTree};

use crate::tokens::{Delim, MacroError, SpanId, Tok};

/// Marks a concrete-typed `async fn` as a lazy WebAssembly code-splitting boundary.
///
/// Supported attribute forms:
/// - `#[rune::split]` — uses the function name as the logical chunk name.
/// - `#[rune::split("logical_chunk")]` — assigns the function to `logical_chunk`.
/// - `#[rune::split("logical_chunk", symbol = "unique_key")]` (or `#[rune::split(symbol = "...")]`)
///   — disambiguates identically named and typed functions placed in the same logical chunk across
///   different modules.
///
/// Rewrites `async fn foo(args...) -> T` to
/// `async fn foo(args...) -> Result<T, rune::split::SplitError>`.
#[proc_macro_attribute]
pub fn split(attr: TokenStream, item: TokenStream) -> TokenStream {
    let mut spans = Vec::new();
    let attr_toks = from_proc_macro(attr, &mut spans);
    let item_toks = from_proc_macro(item, &mut spans);
    match expand::expand_split(&attr_toks, &item_toks) {
        Ok(tokens) => to_proc_macro(&tokens, &spans),
        Err(err) => compile_error_stream(&err, &spans),
    }
}

fn intern_span(span: Span, spans: &mut Vec<Span>) -> SpanId {
    spans.push(span);
    SpanId(spans.len())
}

fn resolve_span(id: SpanId, spans: &[Span]) -> Span {
    id.0.checked_sub(1)
        .and_then(|idx| spans.get(idx).copied())
        .unwrap_or_else(Span::call_site)
}

fn from_proc_macro(stream: TokenStream, spans: &mut Vec<Span>) -> Vec<Tok> {
    let mut out = Vec::new();
    for tree in stream {
        match tree {
            TokenTree::Group(group) => {
                let delim = match group.delimiter() {
                    Delimiter::Parenthesis => Delim::Paren,
                    Delimiter::Bracket => Delim::Bracket,
                    Delimiter::Brace => Delim::Brace,
                    Delimiter::None => Delim::None,
                };
                let span = intern_span(group.span(), spans);
                let inner = from_proc_macro(group.stream(), spans);
                out.push(Tok::Group(delim, inner, span));
            }
            TokenTree::Ident(ident) => {
                let span = intern_span(ident.span(), spans);
                out.push(Tok::Ident(ident.to_string(), span));
            }
            TokenTree::Punct(punct) => {
                let span = intern_span(punct.span(), spans);
                out.push(Tok::Punct(
                    punct.as_char(),
                    punct.spacing() == Spacing::Joint,
                    span,
                ));
            }
            TokenTree::Literal(lit) => {
                let span = intern_span(lit.span(), spans);
                out.push(Tok::Lit(lit.to_string(), span));
            }
        }
    }
    out
}

fn make_ident(name: &str, span: Span) -> Ident {
    if let Some(raw) = name.strip_prefix("r#") {
        Ident::new_raw(raw, span)
    } else {
        Ident::new(name, span)
    }
}

fn to_proc_macro(tokens: &[Tok], spans: &[Span]) -> TokenStream {
    let mut out = TokenStream::new();
    for tok in tokens {
        let tree = match tok {
            Tok::Group(delim, inner, sid) => {
                let d = match delim {
                    Delim::Paren => Delimiter::Parenthesis,
                    Delim::Bracket => Delimiter::Bracket,
                    Delim::Brace => Delimiter::Brace,
                    Delim::None => Delimiter::None,
                };
                let mut group = Group::new(d, to_proc_macro(inner, spans));
                group.set_span(resolve_span(*sid, spans));
                TokenTree::Group(group)
            }
            Tok::Ident(name, sid) => TokenTree::Ident(make_ident(name, resolve_span(*sid, spans))),
            Tok::Punct(ch, joint, sid) => {
                let spacing = if *joint {
                    Spacing::Joint
                } else {
                    Spacing::Alone
                };
                let mut punct = Punct::new(*ch, spacing);
                punct.set_span(resolve_span(*sid, spans));
                TokenTree::Punct(punct)
            }
            Tok::Lit(raw, sid) => {
                let mut lit: Literal = raw.parse().expect("valid Rust literal");
                lit.set_span(resolve_span(*sid, spans));
                TokenTree::Literal(lit)
            }
            Tok::Str(value, sid) => {
                let mut lit = Literal::string(value);
                lit.set_span(resolve_span(*sid, spans));
                TokenTree::Literal(lit)
            }
            Tok::ByteStr(bytes, sid) => {
                let mut lit = Literal::byte_string(bytes);
                lit.set_span(resolve_span(*sid, spans));
                TokenTree::Literal(lit)
            }
            Tok::Usize(value, sid) => {
                let mut lit = Literal::usize_unsuffixed(*value);
                lit.set_span(resolve_span(*sid, spans));
                TokenTree::Literal(lit)
            }
        };
        out.extend(core::iter::once(tree));
    }
    out
}

fn compile_error_stream(err: &MacroError, spans: &[Span]) -> TokenStream {
    to_proc_macro(&crate::tokens::compile_error_tokens(err), spans)
}