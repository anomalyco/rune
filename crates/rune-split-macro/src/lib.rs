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

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{format_ident, quote};
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::{FnArg, ItemFn, LitByteStr, LitStr, Pat, ReturnType, Token, Type};

const FNV1A_64_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_64_PRIME: u64 = 0x0000_0100_0000_01b3;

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
    match expand_split(attr.into(), item.into()) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

struct SplitAttrArgs {
    logical_name: Option<LitStr>,
    symbol: Option<LitStr>,
}

impl Parse for SplitAttrArgs {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut logical_name: Option<LitStr> = None;
        let mut symbol: Option<LitStr> = None;

        if input.is_empty() {
            return Ok(Self {
                logical_name,
                symbol,
            });
        }

        if input.peek(LitStr) {
            logical_name = Some(input.parse::<LitStr>()?);
            if input.is_empty() {
                return Ok(Self {
                    logical_name,
                    symbol,
                });
            }
            let _comma: Token![,] = input.parse()?;
        }

        while !input.is_empty() {
            let key: syn::Ident = input.parse().map_err(|err| {
                syn::Error::new(
                    err.span(),
                    "expected `#[rune::split]`, `#[rune::split(\"logical_chunk\")]`, or `#[rune::split(\"logical_chunk\", symbol = \"name\")]`",
                )
            })?;
            if key != "symbol" {
                return Err(syn::Error::new_spanned(
                    key,
                    "unknown `#[rune::split]` option; only `symbol = \"...\"` is supported",
                ));
            }
            let _eq: Token![=] = input.parse()?;
            let value: LitStr = input.parse()?;
            if symbol.is_some() {
                return Err(syn::Error::new_spanned(
                    value,
                    "duplicate `symbol` option in `#[rune::split]`",
                ));
            }
            symbol = Some(value);

            if !input.is_empty() {
                let _comma: Token![,] = input.parse()?;
            }
        }

        Ok(Self {
            logical_name,
            symbol,
        })
    }
}

fn validate_attr_str(lit: &LitStr, label: &str) -> syn::Result<String> {
    let value = lit.value();
    if value.is_empty() {
        return Err(syn::Error::new(
            lit.span(),
            format!("#[rune::split] {label} cannot be empty"),
        ));
    }
    if value
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(syn::Error::new(
            lit.span(),
            format!("#[rune::split] {label} cannot contain whitespace or control characters"),
        ));
    }
    Ok(value)
}

fn parse_split_attr(
    attr: TokenStream2,
    fn_ident: &syn::Ident,
) -> syn::Result<(String, Option<String>)> {
    let parsed = syn::parse2::<SplitAttrArgs>(attr)?;
    let logical_name = match parsed.logical_name {
        Some(lit) => validate_attr_str(&lit, "logical chunk name")?,
        None => fn_ident.to_string(),
    };
    let symbol_override = match parsed.symbol {
        Some(lit) => Some(validate_attr_str(&lit, "symbol name")?),
        None => None,
    };
    Ok((logical_name, symbol_override))
}

fn expand_split(attr: TokenStream2, item: TokenStream2) -> syn::Result<TokenStream2> {
    let func = syn::parse2::<ItemFn>(item)?;
    let (logical_name, symbol_override) = parse_split_attr(attr, &func.sig.ident)?;
    validate_signature(&func)?;

    let attrs = &func.attrs;
    let vis = &func.vis;
    let fn_ident = &func.sig.ident;
    let block = &func.block;

    let ret_ty: Type = match &func.sig.output {
        ReturnType::Default => syn::parse_quote!(()),
        ReturnType::Type(_, ty) => {
            if let Some(span) = find_impl_trait(ty) {
                return Err(syn::Error::new(
                    span,
                    "#[rune::split] requires a concrete return type (`impl Trait` is not supported)",
                ));
            }
            (**ty).clone()
        }
    };

    let mut wrapper_params = Vec::with_capacity(func.sig.inputs.len());
    let mut arg_idents = Vec::with_capacity(func.sig.inputs.len());
    let mut arg_tys = Vec::with_capacity(func.sig.inputs.len());
    let mut arg_rebinds = Vec::new();

    for (idx, input) in func.sig.inputs.iter().enumerate() {
        let pat_type = match input {
            FnArg::Receiver(recv) => {
                return Err(syn::Error::new_spanned(
                    recv,
                    "#[rune::split] only supports free `async fn` items, not methods with a `self` receiver",
                ));
            }
            FnArg::Typed(pt) => pt,
        };
        if let Some(span) = find_impl_trait(&pat_type.ty) {
            return Err(syn::Error::new(
                span,
                "#[rune::split] requires concrete parameter types (`impl Trait` is not supported)",
            ));
        }
        let ty = &pat_type.ty;
        let pat_attrs = &pat_type.attrs;
        match pat_type.pat.as_ref() {
            Pat::Ident(pi)
                if pi.by_ref.is_none() && pi.subpat.is_none() && pi.attrs.is_empty() =>
            {
                let ident = &pi.ident;
                wrapper_params.push(quote! { #(#pat_attrs)* #ident: #ty });
                arg_idents.push(ident.clone());
                arg_tys.push((**ty).clone());
                if pi.mutability.is_some() {
                    arg_rebinds.push(quote! { let mut #ident = #ident; });
                }
            }
            other_pat => {
                let synth = format_ident!("__rune_split_arg_{idx}");
                wrapper_params.push(quote! { #(#pat_attrs)* #synth: #ty });
                arg_idents.push(synth.clone());
                arg_tys.push((**ty).clone());
                arg_rebinds.push(quote! { let #other_pat = #synth; });
            }
        }
    }

    let symbol_name = split_symbol_name(
        &logical_name,
        symbol_override.as_deref(),
        &fn_ident.to_string(),
        &arg_tys,
        &ret_ty,
    );
    let impl_ident = format_ident!("{symbol_name}");
    let suffix = &symbol_name["__rune_split_impl_".len()..];
    let guard_symbol_name = format!("__rune_split_guard_{suffix}");

    let section_entry = format!("{symbol_name}\t{logical_name}\n");
    let section_len = section_entry.len();
    let section_bytes = LitByteStr::new(section_entry.as_bytes(), Span::call_site());

    let (wasm_param, wasm_pack, wasm_unpack) = if arg_idents.is_empty() {
        (
            quote! { _rune_split_args: *mut ::core::ffi::c_void },
            quote! { ::core::ptr::null_mut() },
            quote! {},
        )
    } else {
        (
            quote! { __rune_split_args: *mut ::core::ffi::c_void },
            quote! {
                ::std::boxed::Box::into_raw(::std::boxed::Box::new((#(#arg_idents,)*)))
                    as *mut ::core::ffi::c_void
            },
            quote! {
                let (#(#arg_idents,)*): (#(#arg_tys,)*) = *unsafe {
                    ::std::boxed::Box::from_raw(__rune_split_args as *mut (#(#arg_tys,)*))
                };
            },
        )
    };

    Ok(quote! {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        #[allow(unexpected_cfgs, unsafe_code)]
        const _: () = {
            const _RUNE_SPLIT_MODULE: &str = ::core::module_path!();
            #[used]
            #[unsafe(link_section = ".rune_split_points")]
            static __RUNE_SPLIT_POINT: [u8; #section_len] = *#section_bytes;
            // Enforces link-time uniqueness per `(chunk, symbol_or_fn, signature)` so duplicate
            // split points in the same logical chunk fail loudly instead of silently colliding.
            #[used]
            #[unsafe(export_name = #guard_symbol_name)]
            static __RUNE_SPLIT_UNIQUE_GUARD: u8 = 0;
        };

        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        #[doc(hidden)]
        #[allow(
            missing_docs,
            unexpected_cfgs,
            unsafe_code,
            clippy::missing_safety_doc,
            clippy::undocumented_unsafe_blocks
        )]
        #[inline(never)]
        #[unsafe(export_name = #symbol_name)]
        pub unsafe extern "C" fn #impl_ident(#wasm_param) -> *mut ::core::ffi::c_void {
            #wasm_unpack
            let __rune_split_fut: ::std::boxed::Box<
                ::std::pin::Pin<::std::boxed::Box<dyn ::core::future::Future<Output = #ret_ty>>>,
            > = ::std::boxed::Box::new(::std::boxed::Box::pin(async move {
                #(#arg_rebinds)*
                #block
            }));
            ::std::boxed::Box::into_raw(__rune_split_fut) as *mut ::core::ffi::c_void
        }

        #(#attrs)*
        #[allow(unexpected_cfgs)]
        #vis async fn #fn_ident(
            #(#wrapper_params),*
        ) -> ::core::result::Result<#ret_ty, ::rune::split::SplitError> {
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            {
                ::rune::split::hook::dispatch(#logical_name, move || async move {
                    #(#arg_rebinds)*
                    #block
                })
                .await
            }
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            {
                #[allow(unsafe_code, clippy::undocumented_unsafe_blocks)]
                {
                    unsafe extern "C" {
                        #[link_name = #symbol_name]
                        fn __rune_split_import(
                            args: *mut ::core::ffi::c_void,
                        ) -> *mut ::core::ffi::c_void;
                    }
                    ::rune::split::loader::ensure_loaded(#logical_name).await?;
                    let __rune_split_args = #wasm_pack;
                    let __rune_split_entry: unsafe extern "C" fn(
                        *mut ::core::ffi::c_void,
                    ) -> *mut ::core::ffi::c_void =
                        ::core::hint::black_box(__rune_split_import);
                    let __rune_split_raw_fut = unsafe { __rune_split_entry(__rune_split_args) };
                    let __rune_split_fut = *unsafe {
                        ::std::boxed::Box::from_raw(
                            __rune_split_raw_fut
                                as *mut ::std::pin::Pin<
                                    ::std::boxed::Box<
                                        dyn ::core::future::Future<Output = #ret_ty>,
                                    >,
                                >,
                        )
                    };
                    ::core::result::Result::Ok(__rune_split_fut.await)
                }
            }
        }
    })
}

fn validate_signature(func: &ItemFn) -> syn::Result<()> {
    if func.sig.asyncness.is_none() {
        return Err(syn::Error::new_spanned(
            func.sig.fn_token,
            "#[rune::split] requires an `async fn`",
        ));
    }
    if let Some(constness) = &func.sig.constness {
        return Err(syn::Error::new_spanned(
            constness,
            "#[rune::split] cannot be used on a `const fn`",
        ));
    }
    if let Some(unsafety) = &func.sig.unsafety {
        return Err(syn::Error::new_spanned(
            unsafety,
            "#[rune::split] does not support `unsafe fn`; keep unsafe blocks inside the body",
        ));
    }
    if let Some(abi) = &func.sig.abi {
        return Err(syn::Error::new_spanned(
            abi,
            "#[rune::split] cannot be used on `extern` functions",
        ));
    }
    if let Some(variadic) = &func.sig.variadic {
        return Err(syn::Error::new_spanned(
            variadic,
            "#[rune::split] does not support variadic functions",
        ));
    }
    if !func.sig.generics.params.is_empty() || func.sig.generics.where_clause.is_some() {
        return Err(syn::Error::new_spanned(
            &func.sig.generics,
            "#[rune::split] does not support generic functions; use concrete parameter and return types",
        ));
    }
    Ok(())
}

fn find_impl_trait(ty: &Type) -> Option<Span> {
    match ty {
        Type::ImplTrait(it) => Some(it.span()),
        Type::Array(a) => find_impl_trait(&a.elem),
        Type::Group(g) => find_impl_trait(&g.elem),
        Type::Paren(p) => find_impl_trait(&p.elem),
        Type::Ptr(p) => find_impl_trait(&p.elem),
        Type::Reference(r) => find_impl_trait(&r.elem),
        Type::Slice(s) => find_impl_trait(&s.elem),
        Type::Tuple(t) => t.elems.iter().find_map(find_impl_trait),
        Type::Path(p) => p.path.segments.iter().find_map(|seg| match &seg.arguments {
            syn::PathArguments::AngleBracketed(ab) => ab.args.iter().find_map(|arg| match arg {
                syn::GenericArgument::Type(inner) => find_impl_trait(inner),
                syn::GenericArgument::AssocType(assoc) => find_impl_trait(&assoc.ty),
                _ => None,
            }),
            syn::PathArguments::Parenthesized(par) => par
                .inputs
                .iter()
                .find_map(find_impl_trait)
                .or_else(|| match &par.output {
                    ReturnType::Default => None,
                    ReturnType::Type(_, out) => find_impl_trait(out),
                }),
            syn::PathArguments::None => None,
        }),
        Type::BareFn(f) => f
            .inputs
            .iter()
            .find_map(|arg| find_impl_trait(&arg.ty))
            .or_else(|| match &f.output {
                ReturnType::Default => None,
                ReturnType::Type(_, out) => find_impl_trait(out),
            }),
        _ => None,
    }
}

fn slugify(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_underscore = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_underscore = false;
        } else if !prev_underscore && !out.is_empty() {
            out.push('_');
            prev_underscore = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        out.push_str("chunk");
    }
    out
}

fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV1A_64_PRIME);
    }
    hash
}

fn push_normalized(dst: &mut String, src: &str) {
    let mut prev_space = false;
    for ch in src.chars() {
        if ch.is_whitespace() {
            if !prev_space && !dst.is_empty() {
                dst.push(' ');
                prev_space = true;
            }
        } else {
            dst.push(ch);
            prev_space = false;
        }
    }
    while dst.ends_with(' ') {
        dst.pop();
    }
}

fn canonical_type_signature(arg_tys: &[Type], ret_ty: &Type) -> String {
    let mut out = String::new();
    for (idx, ty) in arg_tys.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        push_normalized(&mut out, &quote!(#ty).to_string());
    }
    out.push_str("->");
    push_normalized(&mut out, &quote!(#ret_ty).to_string());
    out
}

/// Builds a deterministic, span-independent symbol `__rune_split_impl_<chunk>_<key>_<hash8>`
/// using a 64-bit FNV-1a hash folded to 32 bits over `logical_name`, optional explicit `symbol`,
/// `fn_ident`, and normalized parameter/return type signature tokens.
fn split_symbol_name(
    logical_name: &str,
    symbol_override: Option<&str>,
    fn_ident: &str,
    arg_tys: &[Type],
    ret_ty: &Type,
) -> String {
    let chunk_slug = slugify(logical_name);
    let key_slug = slugify(symbol_override.unwrap_or(fn_ident));
    let sig = canonical_type_signature(arg_tys, ret_ty);

    let mut hash = FNV1A_64_OFFSET;
    hash = fnv1a_update(hash, logical_name.as_bytes());
    hash = fnv1a_update(hash, &[0]);
    if let Some(sym) = symbol_override {
        hash = fnv1a_update(hash, sym.as_bytes());
    }
    hash = fnv1a_update(hash, &[0]);
    hash = fnv1a_update(hash, fn_ident.as_bytes());
    hash = fnv1a_update(hash, &[0]);
    hash = fnv1a_update(hash, sig.as_bytes());
    let folded = ((hash >> 32) ^ hash) as u32;

    format!("__rune_split_impl_{chunk_slug}_{key_slug}_{folded:08x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand_and_parse(attr: TokenStream2, item: TokenStream2) -> String {
        let tokens = expand_split(attr, item).expect("expansion should succeed");
        let _file: syn::File =
            syn::parse2(tokens.clone()).expect("generated split expansion must parse as Rust");
        tokens.to_string()
    }

    #[test]
    fn default_logical_name_uses_fn_ident_and_deterministic_hash() {
        let sym = split_symbol_name(
            "open_editor",
            None,
            "open_editor",
            &[syn::parse_quote!(u32)],
            &syn::parse_quote!(String),
        );
        assert!(sym.starts_with("__rune_split_impl_open_editor_open_editor_"));
        assert_eq!(
            sym.len(),
            "__rune_split_impl_open_editor_open_editor_".len() + 8
        );

        let out = expand_and_parse(
            quote! {},
            quote! {
                pub async fn open_editor(id: u32) -> String {
                    format!("{id}")
                }
            },
        );

        assert!(out.contains("Result < String , :: rune :: split :: SplitError >"));
        assert!(out.contains(":: rune :: split :: hook :: dispatch (\"open_editor\""));
        assert!(out.contains(".rune_split_points"));
        assert!(out.contains("__rune_split_guard_"));
        assert!(out.contains(&sym));
        assert!(out.contains(&format!("b\"{sym}\\topen_editor\\n\"")));
        assert!(out.contains(":: rune :: split :: loader :: ensure_loaded (\"open_editor\")"));
    }

    #[test]
    fn explicit_logical_name_and_unit_return() {
        let sym = split_symbol_name(
            "feature/charts",
            None,
            "build_chart",
            &[],
            &syn::parse_quote!(()),
        );
        assert!(sym.starts_with("__rune_split_impl_feature_charts_build_chart_"));

        let out = expand_and_parse(
            quote! { "feature/charts" },
            quote! {
                async fn build_chart() {}
            },
        );

        assert!(out.contains("Result < () , :: rune :: split :: SplitError >"));
        assert!(out.contains(&sym));
        assert!(out.contains(&format!("b\"{sym}\\tfeature/charts\\n\"")));
        assert!(out.contains(":: rune :: split :: hook :: dispatch (\"feature/charts\""));
    }

    #[test]
    fn explicit_symbol_option_disambiguates_same_chunk_same_fn() {
        let sym_a = split_symbol_name(
            "shared",
            Some("mod_a::open"),
            "open",
            &[],
            &syn::parse_quote!(()),
        );
        let sym_b = split_symbol_name(
            "shared",
            Some("mod_b::open"),
            "open",
            &[],
            &syn::parse_quote!(()),
        );
        assert_ne!(sym_a, sym_b);
        assert!(sym_a.starts_with("__rune_split_impl_shared_mod_a_open_"));
        assert!(sym_b.starts_with("__rune_split_impl_shared_mod_b_open_"));

        let out_a = expand_and_parse(
            quote! { "shared", symbol = "mod_a::open" },
            quote! { async fn open() {} },
        );
        let out_b = expand_and_parse(
            quote! { "shared", symbol = "mod_b::open" },
            quote! { async fn open() {} },
        );
        assert!(out_a.contains(&sym_a));
        assert!(out_b.contains(&sym_b));
        assert!(out_a.contains(":: rune :: split :: hook :: dispatch (\"shared\""));

        let sym_only = expand_and_parse(
            quote! { symbol = "custom_open" },
            quote! { async fn open() {} },
        );
        assert!(sym_only.contains("__rune_split_impl_open_custom_open_"));
        assert!(sym_only.contains(":: rune :: split :: hook :: dispatch (\"open\""));
    }

    #[test]
    fn symbol_hashes_prevent_collisions_and_are_deterministic() {
        let a1 = split_symbol_name(
            "a/b",
            None,
            "open",
            &[syn::parse_quote!(u32)],
            &syn::parse_quote!(()),
        );
        let a2 = split_symbol_name(
            "a/b",
            None,
            "open",
            &[syn::parse_quote!(u32)],
            &syn::parse_quote!(()),
        );
        let b = split_symbol_name(
            "a_b",
            None,
            "open",
            &[syn::parse_quote!(u32)],
            &syn::parse_quote!(()),
        );
        let diff_sig = split_symbol_name(
            "a/b",
            None,
            "open",
            &[syn::parse_quote!(i64)],
            &syn::parse_quote!(()),
        );
        let diff_ret = split_symbol_name(
            "a/b",
            None,
            "open",
            &[syn::parse_quote!(u32)],
            &syn::parse_quote!(String),
        );

        assert_eq!(a1, a2, "symbol generation must be deterministic");
        assert_ne!(a1, b, "raw logical_name differences must hash distinctly");
        assert_ne!(a1, diff_sig, "parameter type differences must hash distinctly");
        assert_ne!(a1, diff_ret, "return type differences must hash distinctly");
    }

    #[test]
    fn handles_mut_and_destructured_params() {
        let out = expand_and_parse(
            quote! { "math" },
            quote! {
                pub async fn sum_pair(mut acc: i32, (a, b): (i32, i32)) -> i32 {
                    acc += a + b;
                    acc
                }
            },
        );

        assert!(out.contains("fn sum_pair (acc : i32 , __rune_split_arg_1 : (i32 , i32))"));
        assert!(out.contains("let mut acc = acc ;"));
        assert!(out.contains("let (a , b) = __rune_split_arg_1 ;"));
    }

    #[test]
    fn rejects_non_async_fn() {
        let err = expand_split(quote! {}, quote! { fn sync_fn() -> u32 { 1 } })
            .expect_err("non-async fn must fail");
        assert!(err.to_string().contains("async fn"));
    }

    #[test]
    fn rejects_generics_and_where_clauses() {
        let err = expand_split(quote! {}, quote! { async fn gen<T>(x: T) -> T { x } })
            .expect_err("generic fn must fail");
        assert!(err.to_string().contains("generic"));

        let err = expand_split(
            quote! {},
            quote! { async fn bounded() where u32: Copy {} },
        )
        .expect_err("where clause must fail");
        assert!(err.to_string().contains("generic"));
    }

    #[test]
    fn rejects_impl_trait_param_and_return() {
        let err = expand_split(quote! {}, quote! { async fn f(x: impl Clone) {} })
            .expect_err("impl Trait param must fail");
        assert!(err.to_string().contains("impl Trait"));

        let err = expand_split(quote! {}, quote! { async fn g() -> impl Clone { 1_u8 } })
            .expect_err("impl Trait return must fail");
        assert!(err.to_string().contains("impl Trait"));
    }

    #[test]
    fn rejects_self_receiver_and_bad_attr_args() {
        let err = expand_split(quote! {}, quote! { async fn m(&self) {} })
            .expect_err("self receiver must fail");
        assert!(err.to_string().contains("self"));

        for bad_attr in [
            quote! { "" },
            quote! { "bad\nname" },
            quote! { 123 },
            quote! { "a", "b" },
            quote! { "a", unknown = "x" },
            quote! { "a", symbol = "" },
            quote! { "a", symbol = "has space" },
            quote! { "a", symbol = "x", symbol = "y" },
        ] {
            assert!(
                expand_split(bad_attr, quote! { async fn ok() {} }).is_err(),
                "invalid attribute must fail"
            );
        }
    }
}