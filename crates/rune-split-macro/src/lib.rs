//! Opt-in `#[rune::split]` attribute macro for lazy WebAssembly code-splitting boundaries.
//!
//! Annotating a concrete-typed `async fn foo(args...) -> T` rewrites its return type to
//! `Result<T, rune::split::SplitError>`:
//! - Outside split WebAssembly builds (`not(all(target_arch = "wasm32", rune_wasm_split))`),
//!   calls dispatch through `rune::split::hook::dispatch`, which executes the body directly with
//!   zero allocation when no test hook is installed.
//! - Under split WebAssembly builds (`all(target_arch = "wasm32", rune_wasm_split)`), the macro
//!   emits a `.rune_split_points` custom-section entry (`<symbol>\t<logical_name>\n`), exports the
//!   concrete body entrypoint (`__rune_split_impl_<slug>`), awaits
//!   `rune::split::loader::ensure_loaded(logical_name)`, and invokes the indirect split import.

#![forbid(unsafe_code)]

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{format_ident, quote};
use syn::spanned::Spanned;
use syn::{FnArg, ItemFn, LitByteStr, LitStr, Pat, ReturnType, Type};

/// Marks a concrete-typed `async fn` as a lazy WebAssembly code-splitting boundary.
///
/// Accepts either `#[rune::split]` (using the function name as the logical chunk name) or
/// `#[rune::split("logical_chunk")]`. Rewrites `async fn foo(args...) -> T` to
/// `async fn foo(args...) -> Result<T, rune::split::SplitError>`.
#[proc_macro_attribute]
pub fn split(attr: TokenStream, item: TokenStream) -> TokenStream {
    match expand_split(attr.into(), item.into()) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

fn expand_split(attr: TokenStream2, item: TokenStream2) -> syn::Result<TokenStream2> {
    let func = syn::parse2::<ItemFn>(item)?;
    let logical_name = parse_logical_name(attr, &func.sig.ident)?;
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

    let slug = split_symbol_slug(&logical_name, &fn_ident.to_string());
    let symbol_name = format!("__rune_split_impl_{slug}");
    let impl_ident = format_ident!("{symbol_name}");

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
            #[used]
            #[unsafe(link_section = ".rune_split_points")]
            static __RUNE_SPLIT_POINT: [u8; #section_len] = *#section_bytes;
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

fn parse_logical_name(attr: TokenStream2, fn_ident: &syn::Ident) -> syn::Result<String> {
    if attr.is_empty() {
        return Ok(fn_ident.to_string());
    }
    let lit = syn::parse2::<LitStr>(attr).map_err(|err| {
        syn::Error::new(
            err.span(),
            "expected either `#[rune::split]` or `#[rune::split(\"logical_chunk\")]`",
        )
    })?;
    let name = lit.value();
    if name.is_empty() {
        return Err(syn::Error::new(
            lit.span(),
            "#[rune::split] logical chunk name cannot be empty",
        ));
    }
    if name
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(syn::Error::new(
            lit.span(),
            "#[rune::split] logical chunk name cannot contain whitespace or control characters",
        ));
    }
    Ok(name)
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

fn split_symbol_slug(logical_name: &str, fn_ident: &str) -> String {
    let fn_slug = slugify(fn_ident);
    let logical_slug = slugify(logical_name);
    if logical_slug == fn_slug {
        fn_slug
    } else {
        format!("{logical_slug}__{fn_slug}")
    }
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
    fn default_logical_name_uses_fn_ident() {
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
        assert!(out.contains("__rune_split_impl_open_editor"));
        assert!(out.contains("b\"__rune_split_impl_open_editor\\topen_editor\\n\""));
        assert!(out.contains(":: rune :: split :: loader :: ensure_loaded (\"open_editor\")"));
    }

    #[test]
    fn explicit_logical_name_and_unit_return() {
        let out = expand_and_parse(
            quote! { "feature/charts" },
            quote! {
                async fn build_chart() {}
            },
        );

        assert!(out.contains("Result < () , :: rune :: split :: SplitError >"));
        assert!(out.contains("__rune_split_impl_feature_charts__build_chart"));
        assert!(out.contains(
            "b\"__rune_split_impl_feature_charts__build_chart\\tfeature/charts\\n\""
        ));
        assert!(out.contains(":: rune :: split :: hook :: dispatch (\"feature/charts\""));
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

        for bad_attr in [quote! { "" }, quote! { "bad\nname" }, quote! { 123 }, quote! { "a", "b" }] {
            assert!(
                expand_split(bad_attr, quote! { async fn ok() {} }).is_err(),
                "invalid attribute must fail"
            );
        }
    }
}