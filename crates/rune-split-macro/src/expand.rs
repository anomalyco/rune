//! Token expansion and deterministic FNV-1a symbol hashing for `#[rune::split]`.

use crate::parse::{
    find_impl_trait, is_self_receiver, is_single_punct, parse_item_fn, parse_split_attr,
    skip_outer_attrs, split_top_level_commas, validate_signature,
};
use crate::tokens::{Delim, MacroError, SpanId, Tok, format_canonical_type, template};

const FNV1A_64_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_64_PRIME: u64 = 0x0000_0100_0000_01b3;

pub(crate) fn expand_split(attr: &[Tok], item: &[Tok]) -> Result<Vec<Tok>, MacroError> {
    let func = parse_item_fn(item)?;
    let (logical_name, symbol_override) = parse_split_attr(attr, func.ident)?;
    validate_signature(&func)?;

    let unit_ty = [Tok::Group(Delim::Paren, Vec::new(), SpanId::default())];
    let ret_ty: &[Tok] = match func.ret_ty {
        None => &unit_ty,
        Some(ty) => {
            if let Some(span) = find_impl_trait(ty) {
                return Err(MacroError::new(
                    span,
                    "#[rune::split] requires a concrete return type (`impl Trait` is not supported)",
                ));
            }
            ty
        }
    };

    let mut wrapper_params = Vec::new();
    let mut arg_idents: Vec<Tok> = Vec::new();
    let mut arg_tys: Vec<&[Tok]> = Vec::new();
    let mut arg_rebinds = Vec::new();

    for (idx, raw_param) in split_top_level_commas(func.params).into_iter().enumerate() {
        let attr_end = skip_outer_attrs(raw_param, 0)?;
        let pat_attrs = &raw_param[..attr_end];
        let rest = &raw_param[attr_end..];
        if rest.is_empty() {
            return Err(MacroError::new(
                func.params_span,
                "expected function parameter",
            ));
        }
        if is_self_receiver(rest) {
            return Err(MacroError::new(
                rest[0].span(),
                "#[rune::split] only supports free `async fn` items, not methods with a `self` receiver",
            ));
        }
        let Some(colon) = (0..rest.len()).find(|&i| is_single_punct(rest, i, ':')) else {
            return Err(MacroError::new(
                rest[0].span(),
                "expected `:` in function parameter",
            ));
        };
        let pat = &rest[..colon];
        let ty = &rest[colon + 1..];
        if pat.is_empty() || ty.is_empty() {
            return Err(MacroError::new(
                rest[0].span(),
                "expected `pattern: Type` parameter",
            ));
        }
        if let Some(span) = find_impl_trait(ty) {
            return Err(MacroError::new(
                span,
                "#[rune::split] requires concrete parameter types (`impl Trait` is not supported)",
            ));
        }
        if idx > 0 {
            wrapper_params.push(Tok::Punct(',', false, SpanId::default()));
        }
        wrapper_params.extend_from_slice(pat_attrs);
        arg_tys.push(ty);

        let simple = match pat {
            [Tok::Ident(name, span)] if name != "_" => Some((false, name.as_str(), *span)),
            [Tok::Ident(m, _), Tok::Ident(name, span)] if m == "mut" && name != "_" => {
                Some((true, name.as_str(), *span))
            }
            _ => None,
        };
        if let Some((is_mut, name, span)) = simple {
            let ident = Tok::Ident(name.to_owned(), span);
            wrapper_params.push(ident.clone());
            wrapper_params.push(Tok::Punct(':', false, SpanId::default()));
            wrapper_params.extend_from_slice(ty);
            if is_mut {
                arg_rebinds.extend(template(
                    "let mut $id = $id;",
                    &[("id", core::slice::from_ref(&ident))],
                ));
            }
            arg_idents.push(ident);
        } else {
            let synth = Tok::Ident(format!("__rune_split_arg_{idx}"), SpanId::default());
            wrapper_params.push(synth.clone());
            wrapper_params.push(Tok::Punct(':', false, SpanId::default()));
            wrapper_params.extend_from_slice(ty);
            arg_rebinds.extend(template(
                "let $pat = $synth;",
                &[("pat", pat), ("synth", core::slice::from_ref(&synth))],
            ));
            arg_idents.push(synth);
        }
    }

    let symbol_name = split_symbol_name(
        &logical_name,
        symbol_override.as_deref(),
        func.ident,
        &arg_tys,
        ret_ty,
    );
    let impl_ident = [Tok::Ident(symbol_name.clone(), SpanId::default())];
    let suffix = &symbol_name["__rune_split_impl_".len()..];
    let guard_symbol_tok = [Tok::Str(
        format!("__rune_split_guard_{suffix}"),
        SpanId::default(),
    )];
    let symbol_tok = [Tok::Str(symbol_name.clone(), SpanId::default())];
    let logical_tok = [Tok::Str(logical_name.clone(), SpanId::default())];

    let section_entry = format!("{symbol_name}\t{logical_name}\n");
    let section_len_tok = [Tok::Usize(section_entry.len(), SpanId::default())];
    let section_bytes_tok = [Tok::ByteStr(
        section_entry.into_bytes(),
        SpanId::default(),
    )];

    let mut arg_tuple_items = Vec::new();
    let mut ty_tuple_items = Vec::new();
    for (ident, ty) in arg_idents.iter().zip(arg_tys.iter()) {
        arg_tuple_items.push(ident.clone());
        arg_tuple_items.push(Tok::Punct(',', false, SpanId::default()));
        ty_tuple_items.extend_from_slice(ty);
        ty_tuple_items.push(Tok::Punct(',', false, SpanId::default()));
    }

    let (wasm_param, wasm_pack, wasm_unpack) = if arg_idents.is_empty() {
        (
            template("_rune_split_args: *mut ::core::ffi::c_void", &[]),
            template("::core::ptr::null_mut()", &[]),
            Vec::new(),
        )
    } else {
        (
            template("__rune_split_args: *mut ::core::ffi::c_void", &[]),
            template(
                "::std::boxed::Box::into_raw(::std::boxed::Box::new(($args))) as *mut ::core::ffi::c_void",
                &[("args", &arg_tuple_items)],
            ),
            template(
                "let ($args): ($tys) = *unsafe { ::std::boxed::Box::from_raw(__rune_split_args as *mut ($tys)) };",
                &[("args", &arg_tuple_items), ("tys", &ty_tuple_items)],
            ),
        )
    };

    let fn_ident_tok = [Tok::Ident(func.ident.to_owned(), func.ident_span)];
    let block_tok = core::slice::from_ref(func.block);

    Ok(template(
        r#"
        #[allow(unexpected_cfgs)]
        const _: () = {
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            #[allow(unsafe_code)]
            const _: () = {
                const _RUNE_SPLIT_MODULE: &str = ::core::module_path!();
                #[used]
                #[unsafe(link_section = ".rune_split_points")]
                static __RUNE_SPLIT_POINT: [u8; $section_len] = *$section_bytes;
                #[used]
                #[unsafe(export_name = $guard_symbol_name)]
                static __RUNE_SPLIT_UNIQUE_GUARD: u8 = 0;
            };

            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            #[doc(hidden)]
            #[allow(
                missing_docs,
                dead_code,
                unsafe_code,
                clippy::missing_safety_doc,
                clippy::undocumented_unsafe_blocks
            )]
            #[inline(never)]
            #[unsafe(export_name = $symbol_name)]
            pub unsafe extern "C" fn $impl_ident($wasm_param) -> *mut ::core::ffi::c_void {
                $wasm_unpack
                let __rune_split_fut: ::std::boxed::Box<
                    ::std::pin::Pin<::std::boxed::Box<dyn ::core::future::Future<Output = $ret_ty>>>,
                > = ::std::boxed::Box::new(::std::boxed::Box::pin(async move {
                    $arg_rebinds
                    $block
                }));
                ::std::boxed::Box::into_raw(__rune_split_fut) as *mut ::core::ffi::c_void
            }
        };

        $attrs
        #[allow(unexpected_cfgs)]
        $vis async fn $fn_ident(
            $wrapper_params
        ) -> ::core::result::Result<$ret_ty, ::rune::split::SplitError> {
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            {
                ::rune::split::hook::dispatch($logical_name, move || async move {
                    $arg_rebinds
                    $block
                })
                .await
            }
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            {
                #[allow(unsafe_code, clippy::undocumented_unsafe_blocks)]
                {
                    unsafe extern "C" {
                        #[link_name = $symbol_name]
                        fn __rune_split_import(
                            args: *mut ::core::ffi::c_void,
                        ) -> *mut ::core::ffi::c_void;
                    }
                    ::rune::split::loader::ensure_loaded($logical_name).await?;
                    let __rune_split_args = $wasm_pack;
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
                                        dyn ::core::future::Future<Output = $ret_ty>,
                                    >,
                                >,
                        )
                    };
                    ::core::result::Result::Ok(__rune_split_fut.await)
                }
            }
        }
        "#,
        &[
            ("section_len", &section_len_tok),
            ("section_bytes", &section_bytes_tok),
            ("guard_symbol_name", &guard_symbol_tok),
            ("symbol_name", &symbol_tok),
            ("impl_ident", &impl_ident),
            ("wasm_param", &wasm_param),
            ("wasm_unpack", &wasm_unpack),
            ("wasm_pack", &wasm_pack),
            ("ret_ty", ret_ty),
            ("arg_rebinds", &arg_rebinds),
            ("block", block_tok),
            ("attrs", func.attrs),
            ("vis", func.vis),
            ("fn_ident", &fn_ident_tok),
            ("wrapper_params", &wrapper_params),
            ("logical_name", &logical_tok),
        ],
    ))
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

fn canonical_type_signature(arg_tys: &[&[Tok]], ret_ty: &[Tok]) -> String {
    let mut out = String::new();
    for (idx, ty) in arg_tys.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        push_normalized(&mut out, &format_canonical_type(ty));
    }
    out.push_str("->");
    push_normalized(&mut out, &format_canonical_type(ret_ty));
    out
}

/// Builds a deterministic, span-independent symbol `__rune_split_impl_<chunk>_<key>_<hash8>`
/// using a 64-bit FNV-1a hash folded to 32 bits over `logical_name`, optional explicit `symbol`,
/// `fn_ident`, and normalized parameter/return type signature tokens.
pub(crate) fn split_symbol_name(
    logical_name: &str,
    symbol_override: Option<&str>,
    fn_ident: &str,
    arg_tys: &[&[Tok]],
    ret_ty: &[Tok],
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