//! Token expansion and deterministic FNV-1a symbol hashing for `#[rune::split]`.

use crate::parse::{
    find_impl_trait, is_self_receiver, is_single_punct, parse_item_fn, parse_split_attr,
    skip_outer_attrs, split_top_level_commas, validate_signature,
};
use crate::tokens::{
    CachedTemplate, Delim, MacroError, SpanId, Tok, format_canonical_type, parse_str_lit,
};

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
                static REBIND_MUT: CachedTemplate = CachedTemplate::new("let mut $id = $id;");
                arg_rebinds.extend(REBIND_MUT.expand(&[("id", core::slice::from_ref(&ident))]));
            }
            arg_idents.push(ident);
        } else {
            let synth = Tok::Ident(format!("__rune_split_arg_{idx}"), SpanId::default());
            wrapper_params.push(synth.clone());
            wrapper_params.push(Tok::Punct(':', false, SpanId::default()));
            wrapper_params.extend_from_slice(ty);
            static REBIND_PAT: CachedTemplate = CachedTemplate::new("let $pat = $synth;");
            arg_rebinds.extend(
                REBIND_PAT.expand(&[("pat", pat), ("synth", core::slice::from_ref(&synth))]),
            );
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
    let mut synth_tuple_items = Vec::new();
    let mut ty_tuple_items = Vec::new();
    for (idx, (ident, ty)) in arg_idents.iter().zip(arg_tys.iter()).enumerate() {
        arg_tuple_items.push(ident.clone());
        arg_tuple_items.push(Tok::Punct(',', false, SpanId::default()));
        synth_tuple_items.push(Tok::Ident(
            format!("__rune_split_arg_{idx}"),
            SpanId::default(),
        ));
        synth_tuple_items.push(Tok::Punct(',', false, SpanId::default()));
        ty_tuple_items.extend_from_slice(ty);
        ty_tuple_items.push(Tok::Punct(',', false, SpanId::default()));
    }

    let fn_ident_tok = [Tok::Ident(func.ident.to_owned(), func.ident_span)];
    let async_body = [build_async_body(arg_rebinds, func.block)];
    let sync_abi =
        is_sync_macro_free_body(func.block) && !matches!(ret_ty, [Tok::Punct('!', _, _)]);

    let (wasm_body_fn, wasm_param, wasm_impl_body, wasm_call) = build_wasm_abi(
        sync_abi,
        arg_idents.is_empty(),
        func.ret_ty.is_some(),
        &wrapper_params,
        &arg_tuple_items,
        &synth_tuple_items,
        &ty_tuple_items,
        ret_ty,
        &async_body,
        &logical_tok,
        &symbol_tok,
    );

    static SPLIT_TEMPLATE: CachedTemplate = CachedTemplate::new(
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
            $wasm_body_fn
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            #[doc(hidden)]
            #[allow(
                missing_docs,
                dead_code,
                unsafe_code,
                clippy::missing_safety_doc,
                clippy::undocumented_unsafe_blocks,
                clippy::let_unit_value,
                clippy::unit_arg,
                clippy::unused_unit
            )]
            #[inline(never)]
            #[unsafe(export_name = $symbol_name)]
            pub unsafe extern "C" fn $impl_ident($wasm_param) -> *mut ::core::ffi::c_void {
                $wasm_impl_body
            }
        };

        $attrs
        #[allow(unexpected_cfgs)]
        $vis async fn $fn_ident(
            $wrapper_params
        ) -> ::core::result::Result<$ret_ty, ::rune::split::SplitError> {
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            {
                ::rune::split::hook::dispatch($logical_name, move || async move $async_body).await
            }
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            {
                #[allow(unsafe_code, clippy::undocumented_unsafe_blocks)]
                {
                    $wasm_call
                }
            }
        }
        "#,
    );

    Ok(SPLIT_TEMPLATE.expand(&[
        ("section_len", &section_len_tok),
        ("section_bytes", &section_bytes_tok),
        ("guard_symbol_name", &guard_symbol_tok),
        ("symbol_name", &symbol_tok),
        ("impl_ident", &impl_ident),
        ("wasm_body_fn", &wasm_body_fn),
        ("wasm_param", wasm_param),
        ("wasm_impl_body", &wasm_impl_body),
        ("wasm_call", &wasm_call),
        ("ret_ty", ret_ty),
        ("async_body", &async_body),
        ("attrs", func.attrs),
        ("vis", func.vis),
        ("fn_ident", &fn_ident_tok),
        ("wrapper_params", &wrapper_params),
        ("logical_name", &logical_tok),
    ]))
}

fn build_wasm_abi(
    sync_abi: bool,
    no_args: bool,
    has_explicit_ret: bool,
    wrapper_params: &[Tok],
    arg_tuple_items: &[Tok],
    synth_tuple_items: &[Tok],
    ty_tuple_items: &[Tok],
    ret_ty: &[Tok],
    async_body: &[Tok],
    logical_tok: &[Tok],
    symbol_tok: &[Tok],
) -> (Vec<Tok>, &'static [Tok], Vec<Tok>, Vec<Tok>) {
    static WASM_ARGS_PARAM: CachedTemplate =
        CachedTemplate::new("__rune_split_args: *mut ::core::ffi::c_void");

    if sync_abi {
        // Emit the user body as a typed sibling `fn` outside `#[allow(unsafe_code)]` so Rust
        // enforces the original parameter/return lifetimes and user parameter names cannot shadow
        // the generated `extern "C"` frame/out pointers.
        static SYNC_BODY_RET: CachedTemplate = CachedTemplate::new(
            r#"
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            #[allow(clippy::too_many_arguments)]
            #[inline(always)]
            fn __rune_split_body($wrapper_params) -> $ret_ty $async_body
            "#,
        );
        static SYNC_BODY_UNIT: CachedTemplate = CachedTemplate::new(
            r#"
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            #[allow(clippy::too_many_arguments)]
            #[inline(always)]
            fn __rune_split_body($wrapper_params) $async_body
            "#,
        );
        let wasm_body_fn = if has_explicit_ret {
            SYNC_BODY_RET.expand(&[
                ("wrapper_params", wrapper_params),
                ("ret_ty", ret_ty),
                ("async_body", async_body),
            ])
        } else {
            SYNC_BODY_UNIT.expand(&[
                ("wrapper_params", wrapper_params),
                ("async_body", async_body),
            ])
        };

        if no_args {
            static SYNC_OUT_PARAM: CachedTemplate =
                CachedTemplate::new("__rune_split_out: *mut ::core::ffi::c_void");
            static SYNC_ZERO_IMPL: CachedTemplate = CachedTemplate::new(
                r#"
                let __rune_split_val: $ret_ty = __rune_split_body();
                unsafe {
                    __rune_split_out.cast::<$ret_ty>().write(__rune_split_val);
                }
                ::core::ptr::null_mut()
                "#,
            );
            static SYNC_ZERO_CALL: CachedTemplate = CachedTemplate::new(
                r#"
                unsafe {
                    ::rune::split::loader::__call_sync_split::<$ret_ty>($logical_name, {
                        unsafe extern "C" {
                            #[link_name = $symbol_name]
                            fn __rune_split_import(
                                args: *mut ::core::ffi::c_void,
                            ) -> *mut ::core::ffi::c_void;
                        }
                        __rune_split_import
                    })
                }
                .await
                "#,
            );
            return (
                wasm_body_fn,
                SYNC_OUT_PARAM.tokens(),
                SYNC_ZERO_IMPL.expand(&[("ret_ty", ret_ty)]),
                SYNC_ZERO_CALL.expand(&[
                    ("ret_ty", ret_ty),
                    ("logical_name", logical_tok),
                    ("symbol_name", symbol_tok),
                ]),
            );
        }

        static SYNC_ARGS_IMPL: CachedTemplate = CachedTemplate::new(
            r#"
            let __rune_split_frame = __rune_split_args
                .cast::<::rune::split::loader::__SyncSplitFrame<($tys), $ret_ty>>();
            let ($synth_args): ($tys) = unsafe {
                (&raw const (*__rune_split_frame).args).read().assume_init()
            };
            let __rune_split_val: $ret_ty = __rune_split_body($synth_args);
            unsafe {
                (&raw mut (*__rune_split_frame).out)
                    .write(::core::mem::MaybeUninit::new(__rune_split_val));
            }
            ::core::ptr::null_mut()
            "#,
        );
        static SYNC_ARGS_CALL: CachedTemplate = CachedTemplate::new(
            r#"
            unsafe {
                ::rune::split::loader::__call_sync_split_args::<($tys), $ret_ty>(
                    $logical_name,
                    ($args),
                    {
                        unsafe extern "C" {
                            #[link_name = $symbol_name]
                            fn __rune_split_import(
                                args: *mut ::core::ffi::c_void,
                            ) -> *mut ::core::ffi::c_void;
                        }
                        __rune_split_import
                    },
                )
            }
            .await
            "#,
        );
        return (
            wasm_body_fn,
            WASM_ARGS_PARAM.tokens(),
            SYNC_ARGS_IMPL.expand(&[
                ("synth_args", synth_tuple_items),
                ("tys", ty_tuple_items),
                ("ret_ty", ret_ty),
            ]),
            SYNC_ARGS_CALL.expand(&[
                ("args", arg_tuple_items),
                ("tys", ty_tuple_items),
                ("ret_ty", ret_ty),
                ("logical_name", logical_tok),
                ("symbol_name", symbol_tok),
            ]),
        );
    }

    static WASM_EMPTY_PARAM: CachedTemplate =
        CachedTemplate::new("_rune_split_args: *mut ::core::ffi::c_void");
    static WASM_NULL_PACK: CachedTemplate = CachedTemplate::new("::core::ptr::null_mut()");
    static WASM_PACK: CachedTemplate = CachedTemplate::new(
        "::std::boxed::Box::into_raw(::std::boxed::Box::new(($args))) as *mut ::core::ffi::c_void",
    );
    static WASM_UNPACK: CachedTemplate = CachedTemplate::new(
        "let ($args): ($tys) = *unsafe { ::std::boxed::Box::from_raw(__rune_split_args as *mut ($tys)) };",
    );
    static ASYNC_IMPL: CachedTemplate = CachedTemplate::new(
        r#"
        $wasm_unpack
        let __rune_split_fut: ::std::boxed::Box<
            ::std::pin::Pin<::std::boxed::Box<dyn ::core::future::Future<Output = $ret_ty>>>,
        > = ::std::boxed::Box::new(::std::boxed::Box::pin(async move $async_body));
        ::std::boxed::Box::into_raw(__rune_split_fut) as *mut ::core::ffi::c_void
        "#,
    );
    static ASYNC_CALL: CachedTemplate = CachedTemplate::new(
        r#"
        unsafe extern "C" {
            #[link_name = $symbol_name]
            fn __rune_split_import(args: *mut ::core::ffi::c_void) -> *mut ::core::ffi::c_void;
        }
        ::rune::split::loader::ensure_loaded($logical_name).await?;
        let __rune_split_args = $wasm_pack;
        let __rune_split_entry: unsafe extern "C" fn(
            *mut ::core::ffi::c_void,
        ) -> *mut ::core::ffi::c_void = ::core::hint::black_box(__rune_split_import);
        let __rune_split_raw_fut = unsafe { __rune_split_entry(__rune_split_args) };
        let __rune_split_fut = *unsafe {
            ::std::boxed::Box::from_raw(
                __rune_split_raw_fut
                    as *mut ::std::pin::Pin<
                        ::std::boxed::Box<dyn ::core::future::Future<Output = $ret_ty>>,
                    >,
            )
        };
        ::core::result::Result::Ok(__rune_split_fut.await)
        "#,
    );

    let (wasm_param, wasm_pack_owned, wasm_unpack) = if no_args {
        (WASM_EMPTY_PARAM.tokens(), None, Vec::new())
    } else {
        (
            WASM_ARGS_PARAM.tokens(),
            Some(WASM_PACK.expand(&[("args", arg_tuple_items)])),
            WASM_UNPACK.expand(&[("args", arg_tuple_items), ("tys", ty_tuple_items)]),
        )
    };
    let wasm_pack = wasm_pack_owned
        .as_deref()
        .unwrap_or_else(|| WASM_NULL_PACK.tokens());
    (
        Vec::new(),
        wasm_param,
        ASYNC_IMPL.expand(&[
            ("wasm_unpack", &wasm_unpack),
            ("ret_ty", ret_ty),
            ("async_body", async_body),
        ]),
        ASYNC_CALL.expand(&[
            ("symbol_name", symbol_tok),
            ("logical_name", logical_tok),
            ("wasm_pack", wasm_pack),
            ("ret_ty", ret_ty),
        ]),
    )
}

/// Returns `true` when `block` contains no `.await` token pair, no inner attribute (`#![...]`),
/// no `macro_rules!` definition, and no macro invocation (`ident!(...)` / `[...]` / `{...}`)
/// anywhere in its token tree (recursing through all delimiter groups).
///
/// Unary `!` (including `if !(...)` and `return !{ ... }`) and `!=` stay eligible for the direct
/// out-pointer ABI, while macro invocations (which could expand to `.await` after this attribute
/// macro runs), `macro_rules!`, and inner attributes stay on the boxed future ABI.
fn is_sync_macro_free_body(block: &Tok) -> bool {
    match block {
        Tok::Group(_, inner, _) => is_sync_macro_free_slice(inner),
        other => !other.is_punct('!'),
    }
}

fn is_sync_macro_free_slice(tokens: &[Tok]) -> bool {
    for (idx, tok) in tokens.iter().enumerate() {
        match tok {
            Tok::Punct('!', _, _) if is_disallowed_bang(tokens, idx) => return false,
            Tok::Punct('.', _, _)
                if tokens.get(idx + 1).is_some_and(|next| next.is_ident("await")) =>
            {
                return false;
            }
            Tok::Group(_, inner, _) if !is_sync_macro_free_slice(inner) => return false,
            _ => {}
        }
    }
    true
}

fn is_disallowed_bang(tokens: &[Tok], idx: usize) -> bool {
    let prev = idx.checked_sub(1).map(|i| &tokens[i]);
    let next = tokens.get(idx + 1);
    if matches!(
        (&tokens[idx], next),
        (Tok::Punct('!', true, _), Some(Tok::Punct('=', _, _)))
    ) {
        return false;
    }
    if matches!(
        (prev, next),
        (
            Some(Tok::Punct('#', _, _)),
            Some(Tok::Group(Delim::Bracket, _, _)),
        )
    ) || matches!(prev, Some(Tok::Group(Delim::None, _, _)))
    {
        return true;
    }
    if let Some(Tok::Ident(name, _)) = prev {
        if name == "macro_rules" {
            return true;
        }
        let allows_unary_group = matches!(
            name.as_str(),
            "if" | "while"
                | "match"
                | "return"
                | "break"
                | "in"
                | "else"
                | "as"
                | "yield"
                | "become"
        );
        return !allows_unary_group && matches!(next, Some(Tok::Group(_, _, _)));
    }
    false
}

/// Builds the `async move { ... }` body group, splicing `block`'s inner tokens directly when safe
/// so single-expression bodies do not trigger `unused_braces` while preserving `body_span`.
///
/// When `arg_rebinds` precede the body, inner braces are retained if `block` starts with an inner
/// attribute (`#![...]`, only legal before statements), contains a top-level item (including
/// qualified `fn` items such as `async unsafe extern "C" fn`), or has a statement-position macro
/// invocation that could expand to a hoisting item ahead of the parameter rebindings.
fn build_async_body(mut arg_rebinds: Vec<Tok>, block: &Tok) -> Tok {
    match block {
        Tok::Group(Delim::Brace, inner, body_span)
            if arg_rebinds.is_empty() || !needs_inner_block(inner) =>
        {
            arg_rebinds.extend_from_slice(inner);
            Tok::Group(Delim::Brace, arg_rebinds, *body_span)
        }
        other => {
            arg_rebinds.push(other.clone());
            Tok::Group(Delim::Brace, arg_rebinds, SpanId::default())
        }
    }
}

fn starts_with_fn_item(tokens: &[Tok]) -> bool {
    let mut i = 0;
    if tokens.get(i).is_some_and(|t| t.is_ident("pub")) {
        i += 1;
        if matches!(tokens.get(i), Some(Tok::Group(Delim::Paren, _, _))) {
            i += 1;
        }
    }
    if tokens.get(i).is_some_and(|t| t.is_ident("default")) {
        i += 1;
    }
    if tokens.get(i).is_some_and(|t| t.is_ident("const")) {
        i += 1;
    }
    if tokens.get(i).is_some_and(|t| t.is_ident("async")) {
        i += 1;
    }
    if tokens.get(i).is_some_and(|t| t.is_ident("gen")) {
        i += 1;
    }
    if tokens
        .get(i)
        .is_some_and(|t| t.is_ident("unsafe") || t.is_ident("safe"))
    {
        i += 1;
    }
    if tokens.get(i).is_some_and(|t| t.is_ident("extern")) {
        i += 1;
        if matches!(tokens.get(i), Some(Tok::Str(_, _)))
            || matches!(tokens.get(i), Some(Tok::Lit(raw, _)) if parse_str_lit(raw).is_some())
        {
            i += 1;
        }
    }
    tokens.get(i).is_some_and(|t| t.is_ident("fn"))
}

fn starts_with_macro_call(tokens: &[Tok]) -> bool {
    let mut i = 0;
    if tokens.get(i).is_some_and(|t| t.is_punct(':'))
        && tokens.get(i + 1).is_some_and(|t| t.is_punct(':'))
    {
        i += 2;
    }
    if !matches!(tokens.get(i), Some(Tok::Ident(_, _))) {
        return false;
    }
    i += 1;
    while tokens.get(i).is_some_and(|t| t.is_punct(':'))
        && tokens.get(i + 1).is_some_and(|t| t.is_punct(':'))
    {
        if !matches!(tokens.get(i + 2), Some(Tok::Ident(_, _))) {
            return false;
        }
        i += 3;
    }
    tokens.get(i).is_some_and(|t| t.is_punct('!'))
        && matches!(
            tokens.get(i + 1),
            Some(Tok::Group(
                Delim::Paren | Delim::Bracket | Delim::Brace,
                _,
                _
            ))
        )
}

fn needs_inner_block(inner: &[Tok]) -> bool {
    if matches!(
        inner,
        [
            Tok::Punct('#', _, _),
            Tok::Punct('!', _, _),
            Tok::Group(Delim::Bracket, _, _),
            ..
        ]
    ) {
        return true;
    }
    let mut i = 0;
    let mut at_stmt_start = true;
    while i < inner.len() {
        if at_stmt_start {
            if matches!(inner[i], Tok::Punct('#', _, _))
                && matches!(inner.get(i + 1), Some(Tok::Group(Delim::Bracket, _, _)))
            {
                i += 2;
                continue;
            }
            if starts_with_fn_item(&inner[i..]) || starts_with_macro_call(&inner[i..]) {
                return true;
            }
            if let Tok::Ident(kw, _) = &inner[i] {
                let is_item = match kw.as_str() {
                    "use" | "static" | "struct" | "enum" | "trait" | "type" | "mod" | "extern"
                    | "pub" => true,
                    "const" | "unsafe" => matches!(inner.get(i + 1), Some(Tok::Ident(_, _))),
                    "union" => matches!(inner.get(i + 1), Some(Tok::Ident(n, _)) if n != "as"),
                    "macro_rules" => inner.get(i + 1).is_some_and(|t| t.is_punct('!')),
                    _ => false,
                };
                if is_item {
                    return true;
                }
            }
        }
        at_stmt_start = matches!(
            inner[i],
            Tok::Punct(';', _, _) | Tok::Group(Delim::Brace, _, _)
        );
        i += 1;
    }
    false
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