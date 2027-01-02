//! A syntax guard, not a size_of guess: same-size field/type/signature edits are incompatible too.

#![forbid(unsafe_code)]

mod depth;

use std::path::{Path, PathBuf};

use std::collections::HashSet;

use quote::ToTokens;
use syn::parse::Parser;
use syn::visit::Visit;
use syn::visit_mut::{self, VisitMut};

const SAFE_MACROS: &[&str] = &[
    "format", "format_args", "vec", "matches", "println", "eprintln",
    "assert", "assert_eq", "debug_assert", "panic", "unreachable", "todo",
];

fn inert(attrs: &[syn::Attribute]) -> bool {
    const INERT: &[&str] = &["doc", "inline", "cold", "allow"];
    attrs.iter().all(|a| a.path().get_ident().is_some_and(|i| INERT.iter().any(|s| i == s)))
}

fn is_safe_macro(m: &syn::Macro) -> bool {
    m.path.get_ident().is_some_and(|i| SAFE_MACROS.iter().any(|s| i == s))
}

fn is_concat_of_literals(m: &syn::Macro) -> bool {
    if !m.path.is_ident("concat") { return false; }
    syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated
        .parse2(m.tokens.clone())
        .is_ok_and(|args| args.iter().all(|arg| matches!(arg, syn::Expr::Lit(_))))
}

fn unwrap_type(mut ty: &syn::Type) -> &syn::Type {
    loop {
        match ty {
            syn::Type::Group(g) => ty = &g.elem,
            syn::Type::Paren(p) => ty = &p.elem,
            _ => return ty,
        }
    }
}

fn primitive_ident(ty: &syn::Type) -> Option<&syn::Ident> {
    let syn::Type::Path(p) = unwrap_type(ty) else { return None; };
    if p.qself.is_some() { return None; }
    // Indexed in place: no `Vec` of segment references per type looked at.
    let segs = &p.path.segments;
    match segs.len() {
        1 if segs[0].arguments.is_empty() => Some(&segs[0].ident),
        3 => {
            let (root, prim, only) = (&segs[0], &segs[1], &segs[2]);
            ((root.ident == "core" || root.ident == "std")
                && root.arguments.is_empty()
                && prim.ident == "primitive"
                && prim.arguments.is_empty()
                && only.arguments.is_empty())
                .then_some(&only.ident)
        }
        _ => None,
    }
}

const CONST_GENERIC_SCALARS: &[&str] = &[
    "i8", "i16", "i32", "i64", "i128", "isize",
    "u8", "u16", "u32", "u64", "u128", "usize",
    "bool", "char",
];

/// Types that can serve as Rust const-generic parameters, array lengths, or enum discriminants.
/// Compares the ident against borrowed names, as `inert` does: no `String` per check.
fn is_const_generic_scalar(ty: &syn::Type) -> bool {
    primitive_ident(ty).is_some_and(|id| CONST_GENERIC_SCALARS.iter().any(|s| id == s))
}

fn is_primitive_type(ty: &syn::Type) -> bool {
    is_const_generic_scalar(ty) || primitive_ident(ty).is_some_and(|id| id == "f32" || id == "f64")
}

fn is_static_or_elided_ref(r: &syn::TypeReference) -> bool {
    r.mutability.is_none() && r.lifetime.as_ref().is_none_or(|lt| lt.ident == "static")
}

/// Primitive, `&str`, fixed arrays, slices, or tuples built strictly from them.
fn is_value_type(ty: &syn::Type) -> bool {
    let ty = unwrap_type(ty);
    if is_primitive_type(ty) { return true; }
    match ty {
        syn::Type::Reference(r) if is_static_or_elided_ref(r) => {
            let elem = unwrap_type(&r.elem);
            if primitive_ident(elem).is_some_and(|id| id == "str") { return true; }
            match elem {
                syn::Type::Slice(s) => is_value_type(&s.elem),
                syn::Type::Array(a) => is_value_type(&a.elem),
                _ => false,
            }
        }
        syn::Type::Array(a) => is_value_type(&a.elem),
        syn::Type::Tuple(t) => t.elems.iter().all(is_value_type),
        _ => false,
    }
}

fn is_forbidden_const_type(ty: &syn::Type) -> bool {
    match unwrap_type(ty) {
        syn::Type::BareFn(_) | syn::Type::TraitObject(_) | syn::Type::ImplTrait(_)
        | syn::Type::Ptr(_) | syn::Type::Macro(_) | syn::Type::Infer(_)
        | syn::Type::Never(_) | syn::Type::Verbatim(_) => true,
        syn::Type::Reference(r) => r.mutability.is_some() || is_forbidden_const_type(&r.elem),
        syn::Type::Array(a) => is_forbidden_const_type(&a.elem),
        syn::Type::Slice(s) => is_forbidden_const_type(&s.elem),
        syn::Type::Tuple(t) => t.elems.iter().any(is_forbidden_const_type),
        _ => false,
    }
}

fn is_pure_const_expr(expr: &syn::Expr, allow_constructors: bool) -> bool {
    match expr {
        syn::Expr::Lit(l) => l.attrs.is_empty(),
        syn::Expr::Unary(u) => u.attrs.is_empty()
            && matches!(u.op, syn::UnOp::Neg(_) | syn::UnOp::Not(_))
            && is_pure_const_expr(&u.expr, allow_constructors),
        syn::Expr::Binary(b) => b.attrs.is_empty()
            && is_pure_const_expr(&b.left, allow_constructors)
            && is_pure_const_expr(&b.right, allow_constructors),
        syn::Expr::Cast(c) => c.attrs.is_empty()
            && is_pure_const_expr(&c.expr, allow_constructors)
            && is_primitive_type(&c.ty),
        syn::Expr::Paren(p) => p.attrs.is_empty() && is_pure_const_expr(&p.expr, allow_constructors),
        syn::Expr::Group(g) => g.attrs.is_empty() && is_pure_const_expr(&g.expr, allow_constructors),
        syn::Expr::Array(a) => a.attrs.is_empty() && a.elems.iter().all(|e| is_pure_const_expr(e, allow_constructors)),
        syn::Expr::Repeat(r) => r.attrs.is_empty()
            && is_pure_const_expr(&r.expr, allow_constructors)
            && is_pure_const_expr(&r.len, false),
        syn::Expr::Reference(r) => r.attrs.is_empty()
            && r.mutability.is_none()
            && is_pure_const_expr(&r.expr, allow_constructors),
        syn::Expr::Tuple(t) => t.attrs.is_empty() && t.elems.iter().all(|e| is_pure_const_expr(e, allow_constructors)),
        syn::Expr::Path(p) => p.attrs.is_empty()
            && p.qself.is_none()
            && p.path.segments.iter().all(|s| s.arguments.is_empty()),
        syn::Expr::Macro(m) => m.attrs.is_empty() && is_concat_of_literals(&m.mac),
        syn::Expr::Struct(s) if allow_constructors => s.attrs.is_empty()
            && s.qself.is_none()
            && s.fields.iter().all(|f| f.attrs.is_empty() && is_pure_const_expr(&f.expr, true))
            && s.rest.as_deref().is_none_or(|e| is_pure_const_expr(e, true)),
        syn::Expr::Call(c) if allow_constructors => c.attrs.is_empty()
            && matches!(&*c.func, syn::Expr::Path(p) if p.qself.is_none() && p.attrs.is_empty())
            && c.args.iter().all(|e| is_pure_const_expr(e, true)),
        syn::Expr::MethodCall(m) if allow_constructors => m.attrs.is_empty()
            && is_pure_const_expr(&m.receiver, true)
            && m.args.iter().all(|e| is_pure_const_expr(e, true)),
        _ => false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConstScrubMode {
    None,
    WholeValue,
    LiteralLeaves,
}

fn const_scrub_mode(
    ident: &syn::Ident,
    vis: &syn::Visibility,
    attrs: &[syn::Attribute],
    generics: &syn::Generics,
    ty: &syn::Type,
    expr: &syn::Expr,
    has_external_mod: bool,
    has_crate_context: bool,
) -> ConstScrubMode {
    if ident == "_" || !inert(attrs) || !generics.params.is_empty()
        || generics.where_clause.is_some() || is_forbidden_const_type(ty)
    {
        return ConstScrubMode::None;
    }
    let may_escape = !matches!(vis, syn::Visibility::Inherited) || has_external_mod;
    if is_const_generic_scalar(ty) && may_escape && !has_crate_context {
        return ConstScrubMode::None;
    }
    if is_value_type(ty) && is_pure_const_expr(expr, false) {
        ConstScrubMode::WholeValue
    } else if !is_const_generic_scalar(ty) && is_pure_const_expr(expr, true) {
        ConstScrubMode::LiteralLeaves
    } else {
        ConstScrubMode::None
    }
}

fn normalize_lit(lit: &mut syn::Lit) {
    *lit = match lit {
        syn::Lit::Int(i) => syn::parse_str::<syn::Lit>(&format!("0{}", i.suffix())).unwrap_or_else(|_| syn::parse_quote!(0)),
        syn::Lit::Float(f) => syn::parse_str::<syn::Lit>(&format!("0.0{}", f.suffix())).unwrap_or_else(|_| syn::parse_quote!(0.0)),
        syn::Lit::Str(_) => syn::parse_quote!(""),
        syn::Lit::ByteStr(_) => syn::parse_quote!(b""),
        syn::Lit::CStr(_) => syn::parse_quote!(c""),
        syn::Lit::Byte(_) => syn::parse_quote!(b'\0'),
        syn::Lit::Char(_) => syn::parse_quote!('_'),
        syn::Lit::Bool(_) => syn::parse_quote!(false),
        _ => return,
    };
}

fn take_negated_numeric_lit(expr: &mut syn::Expr) -> bool {
    let is_neg_lit = matches!(
        expr,
        syn::Expr::Unary(u)
            if matches!(u.op, syn::UnOp::Neg(_))
                && matches!(
                    &*u.expr,
                    syn::Expr::Lit(l) if matches!(l.lit, syn::Lit::Int(_) | syn::Lit::Float(_))
                )
    );
    if !is_neg_lit {
        return false;
    }
    let placeholder = syn::Expr::Verbatim(proc_macro2::TokenStream::new());
    if let syn::Expr::Unary(u) = std::mem::replace(expr, placeholder) {
        let mut inner = *u.expr;
        if let syn::Expr::Lit(l) = &mut inner {
            normalize_lit(&mut l.lit);
        }
        *expr = inner;
    }
    true
}

fn scrub_constructor_literals(expr: &mut syn::Expr) {
    let mut stack = vec![expr];
    while let Some(cur) = stack.pop() {
        if take_negated_numeric_lit(cur) {
            continue;
        }
        match cur {
            syn::Expr::Lit(l) => normalize_lit(&mut l.lit),
            syn::Expr::Unary(u) => stack.push(&mut u.expr),
            syn::Expr::Binary(b) => { stack.push(&mut b.right); stack.push(&mut b.left); }
            syn::Expr::Cast(c) => stack.push(&mut c.expr),
            syn::Expr::Paren(p) => stack.push(&mut p.expr),
            syn::Expr::Group(g) => stack.push(&mut g.expr),
            syn::Expr::Array(a) => stack.extend(a.elems.iter_mut()),
            syn::Expr::Repeat(r) => stack.push(&mut r.expr), // Keep `r.len` exact.
            syn::Expr::Reference(r) => stack.push(&mut r.expr),
            syn::Expr::Tuple(t) => stack.extend(t.elems.iter_mut()),
            syn::Expr::Struct(s) => {
                if let Some(rest) = &mut s.rest { stack.push(rest); }
                stack.extend(s.fields.iter_mut().map(|f| &mut f.expr));
            }
            syn::Expr::Call(c) => stack.extend(c.args.iter_mut()),
            syn::Expr::MethodCall(m) => {
                stack.extend(m.args.iter_mut());
                stack.push(&mut m.receiver);
            }
            syn::Expr::Macro(m) if is_concat_of_literals(&m.mac) => m.mac.tokens = quote::quote!(""),
            _ => {}
        }
    }
}

fn collect_token_stream_idents(tokens: impl ToTokens, out: &mut HashSet<String>) {
    let mut stack = vec![tokens.to_token_stream().into_iter()];
    while let Some(iter) = stack.last_mut() {
        match iter.next() {
            Some(proc_macro2::TokenTree::Group(g)) => stack.push(g.stream().into_iter()),
            Some(proc_macro2::TokenTree::Ident(ident)) => {
                out.insert(ident.to_string());
            }
            Some(proc_macro2::TokenTree::Punct(_) | proc_macro2::TokenTree::Literal(_)) => {}
            None => {
                stack.pop();
            }
        }
    }
}

fn collect_non_doc_attr_idents(attrs: &[syn::Attribute], out: &mut HashSet<String>) {
    for attr in attrs {
        if !attr.path().is_ident("doc") { collect_token_stream_idents(attr, out); }
    }
}

fn collect_use_rename_idents(tree: &syn::UseTree, out: &mut HashSet<String>) {
    match tree {
        syn::UseTree::Path(p) => collect_use_rename_idents(&p.tree, out),
        syn::UseTree::Rename(r) => { out.insert(r.ident.to_string()); }
        syn::UseTree::Group(g) => g.items.iter().for_each(|i| collect_use_rename_idents(i, out)),
        syn::UseTree::Name(_) | syn::UseTree::Glob(_) => {}
    }
}

fn visit_safe_macro_args<V: for<'a> Visit<'a>>(visitor: &mut V, m: &syn::Macro) -> bool {
    if !is_safe_macro(m) { return false; }
    if m.path.is_ident("vec") {
        let tokens = &m.tokens;
        if let Ok(expr) = syn::parse2::<syn::Expr>(quote::quote!([#tokens])) {
            visitor.visit_expr(&expr);
            return true;
        }
    } else if let Ok(args) = syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated.parse2(m.tokens.clone()) {
        for arg in args { visitor.visit_expr(&arg); }
        return true;
    }
    false
}

#[derive(Default)]
struct BodyPinned {
    pinned: HashSet<String>,
    local_consts: Vec<(String, bool, HashSet<String>)>,
}

impl<'ast> Visit<'ast> for BodyPinned {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if let syn::Item::Const(c) = item {
            collect_non_doc_attr_idents(&c.attrs, &mut self.pinned);
            collect_token_stream_idents(&c.generics, &mut self.pinned);
            collect_token_stream_idents(&c.ty, &mut self.pinned);
            let mut init_idents = HashSet::new();
            collect_token_stream_idents(&c.expr, &mut init_idents);
            let mode = const_scrub_mode(&c.ident, &syn::Visibility::Inherited, &c.attrs, &c.generics, &c.ty, &c.expr, false, true);
            self.local_consts.push((c.ident.to_string(), mode != ConstScrubMode::None, init_idents));
        } else {
            collect_token_stream_idents(item, &mut self.pinned);
        }
    }

    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        if !visit_safe_macro_args(self, m) { collect_token_stream_idents(m, &mut self.pinned); }
    }
}

fn propagate_pinned(pinned: &mut HashSet<String>, consts: &[(String, bool, HashSet<String>)]) {
    let mut changed = true;
    while changed {
        changed = false;
        for (name, eligible, init_idents) in consts {
            if !eligible || pinned.contains(name) {
                for id in init_idents {
                    // Probe by borrow first: an ident already pinned (most, after the first round)
                    // is not cloned only to be thrown away.
                    if !pinned.contains(id) {
                        pinned.insert(id.clone());
                        changed = true;
                    }
                }
            }
        }
    }
}

struct FileAnalysis {
    pinned: HashSet<String>,
    consts: Vec<(String, bool, HashSet<String>)>,
    has_external_mod: bool,
}

fn analyze_fn(sig: &syn::Signature, attrs: &[syn::Attribute], block: &syn::Block, is_free_main: bool, pinned: &mut HashSet<String>) {
    collect_non_doc_attr_idents(attrs, pinned);
    collect_token_stream_idents(sig, pinned);
    if is_free_main || sig.constness.is_some() || !inert(attrs) {
        collect_token_stream_idents(block, pinned);
    } else {
        let mut body = BodyPinned::default();
        body.visit_block(block);
        propagate_pinned(&mut body.pinned, &body.local_consts);
        pinned.extend(body.pinned);
    }
}

fn analyze_const(
    ident: &syn::Ident,
    vis: &syn::Visibility,
    attrs: &[syn::Attribute],
    generics: &syn::Generics,
    ty: &syn::Type,
    expr: &syn::Expr,
    has_external_mod: bool,
    has_crate_context: bool,
    out: &mut FileAnalysis,
) {
    collect_non_doc_attr_idents(attrs, &mut out.pinned);
    collect_token_stream_idents(generics, &mut out.pinned);
    collect_token_stream_idents(ty, &mut out.pinned);
    let mut init_idents = HashSet::new();
    collect_token_stream_idents(expr, &mut init_idents);
    let mode = const_scrub_mode(ident, vis, attrs, generics, ty, expr, has_external_mod, has_crate_context);
    out.consts.push((ident.to_string(), mode != ConstScrubMode::None, init_idents));
}

fn analyze_items(items: &[syn::Item], has_external_mod: bool, has_crate_context: bool, out: &mut FileAnalysis) {
    let mut stack = vec![items.iter()];
    while let Some(iter) = stack.last_mut() {
        let Some(item) = iter.next() else {
            stack.pop();
            continue;
        };
        match item {
            syn::Item::Mod(m) => {
                collect_non_doc_attr_idents(&m.attrs, &mut out.pinned);
                if let Some((_, sub)) = &m.content { stack.push(sub.iter()); }
            }
            syn::Item::Use(u) => {
                collect_non_doc_attr_idents(&u.attrs, &mut out.pinned);
                collect_use_rename_idents(&u.tree, &mut out.pinned);
            }
            syn::Item::Fn(f) => analyze_fn(&f.sig, &f.attrs, &f.block, f.sig.ident == "main", &mut out.pinned),
            syn::Item::Impl(i) => {
                collect_non_doc_attr_idents(&i.attrs, &mut out.pinned);
                collect_token_stream_idents(&i.generics, &mut out.pinned);
                if let Some((_, path, _)) = &i.trait_ { collect_token_stream_idents(path, &mut out.pinned); }
                collect_token_stream_idents(&i.self_ty, &mut out.pinned);
                if i.trait_.is_some() || !inert(&i.attrs) {
                    i.items.iter().for_each(|m| collect_token_stream_idents(m, &mut out.pinned));
                } else {
                    for member in &i.items {
                        match member {
                            syn::ImplItem::Fn(f) => analyze_fn(&f.sig, &f.attrs, &f.block, false, &mut out.pinned),
                            syn::ImplItem::Const(c) => analyze_const(&c.ident, &c.vis, &c.attrs, &c.generics, &c.ty, &c.expr, has_external_mod, has_crate_context, out),
                            other => collect_token_stream_idents(other, &mut out.pinned),
                        }
                    }
                }
            }
            syn::Item::Const(c) => analyze_const(&c.ident, &c.vis, &c.attrs, &c.generics, &c.ty, &c.expr, has_external_mod, has_crate_context, out),
            other => collect_token_stream_idents(other, &mut out.pinned),
        }
    }
}

fn file_has_external_mod(items: &[syn::Item]) -> bool {
    let mut stack = vec![items];
    while let Some(slice) = stack.pop() {
        for item in slice {
            if let syn::Item::Mod(m) = item {
                match &m.content {
                    Some((_, sub)) => stack.push(sub),
                    None => return true,
                }
            }
        }
    }
    false
}

fn analyze_file(ast: &syn::File, has_crate_context: bool) -> FileAnalysis {
    let has_external_mod = file_has_external_mod(&ast.items);
    let mut out = FileAnalysis { pinned: HashSet::new(), consts: Vec::new(), has_external_mod };
    collect_non_doc_attr_idents(&ast.attrs, &mut out.pinned);
    analyze_items(&ast.items, has_external_mod, has_crate_context, &mut out);
    out
}

fn collect_crate_pinned<'a>(other_sources: impl IntoIterator<Item = &'a str>) -> Result<HashSet<String>, syn::Error> {
    let mut pinned = HashSet::new();
    let mut consts = Vec::new();
    for src in other_sources {
        let ast = depth::parse_file_bounded(src)?;
        let analysis = analyze_file(&ast, true);
        pinned.extend(analysis.pinned);
        consts.extend(analysis.consts);
    }
    propagate_pinned(&mut pinned, &consts);
    Ok(pinned)
}

#[derive(Default)]
struct Contracts {
    items: Vec<String>,
    block_pinned: HashSet<String>,
}

impl<'ast> Visit<'ast> for Contracts {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if let syn::Item::Const(c) = item {
            let mode = const_scrub_mode(&c.ident, &syn::Visibility::Inherited, &c.attrs, &c.generics, &c.ty, &c.expr, false, true);
            if mode != ConstScrubMode::None && !self.block_pinned.contains(&c.ident.to_string()) {
                return;
            }
        }
        self.items.push(item.to_token_stream().to_string());
    }

    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        if !visit_safe_macro_args(self, m) {
            self.items.push(m.to_token_stream().to_string());
        }
    }
}

struct Scrub {
    contracts: Contracts,
    pinned: HashSet<String>,
    has_external_mod: bool,
    has_crate_context: bool,
}

impl Scrub {
    fn body(&mut self, sig: &syn::Signature, attrs: &[syn::Attribute], block: &mut syn::Block) {
        if sig.constness.is_some() || !inert(attrs) { return; }
        let mut body_pinned = BodyPinned::default();
        body_pinned.visit_block(block);
        propagate_pinned(&mut body_pinned.pinned, &body_pinned.local_consts);
        self.contracts.block_pinned = body_pinned.pinned;
        self.contracts.visit_block(block);
        self.contracts.block_pinned.clear();
        *block = syn::parse_quote!({});
    }

    fn scrub_const(&self, ident: &syn::Ident, vis: &syn::Visibility, attrs: &[syn::Attribute], generics: &syn::Generics, ty: &syn::Type, expr: &mut syn::Expr) {
        if self.pinned.contains(&ident.to_string()) { return; }
        match const_scrub_mode(ident, vis, attrs, generics, ty, expr, self.has_external_mod, self.has_crate_context) {
            ConstScrubMode::None => {}
            ConstScrubMode::WholeValue => *expr = syn::parse_quote!(()),
            ConstScrubMode::LiteralLeaves => scrub_constructor_literals(expr),
        }
    }
}

impl VisitMut for Scrub {
    fn visit_item_fn_mut(&mut self, f: &mut syn::ItemFn) {
        if f.sig.ident == "main" { return; }
        self.body(&f.sig, &f.attrs, &mut f.block);
    }

    fn visit_item_const_mut(&mut self, c: &mut syn::ItemConst) {
        self.scrub_const(&c.ident, &c.vis, &c.attrs, &c.generics, &c.ty, &mut c.expr);
    }

    fn visit_item_impl_mut(&mut self, i: &mut syn::ItemImpl) {
        if i.trait_.is_some() || !inert(&i.attrs) { return; }
        for item in &mut i.items {
            match item {
                syn::ImplItem::Fn(f) => self.body(&f.sig, &f.attrs, &mut f.block),
                syn::ImplItem::Const(c) => self.scrub_const(&c.ident, &c.vis, &c.attrs, &c.generics, &c.ty, &mut c.expr),
                _ => {}
            }
        }
    }

    fn visit_item_mod_mut(&mut self, m: &mut syn::ItemMod) {
        if !inert(&m.attrs) { return; }
        visit_mut::visit_item_mod_mut(self, m);
    }
}

fn contract_ast_with_pinned(mut ast: syn::File, crate_pinned: Option<&HashSet<String>>) -> String {
    let has_crate_context = crate_pinned.is_some();
    let mut analysis = analyze_file(&ast, has_crate_context);
    if let Some(extra) = crate_pinned {
        // Probe by borrow first: an ident this file already pins is not cloned only to be dropped.
        for id in extra {
            if !analysis.pinned.contains(id) {
                analysis.pinned.insert(id.clone());
            }
        }
    }
    propagate_pinned(&mut analysis.pinned, &analysis.consts);
    let mut scrub = Scrub {
        contracts: Contracts::default(),
        pinned: analysis.pinned,
        has_external_mod: analysis.has_external_mod,
        has_crate_context,
    };
    scrub.visit_file_mut(&mut ast);
    format!("{}\n{:?}", ast.to_token_stream(), scrub.contracts.items)
}

#[cfg(test)]
fn contract_with_pinned(src: &str, crate_pinned: Option<&HashSet<String>>) -> Result<String, syn::Error> {
    let ast = depth::parse_file_bounded(src)?;
    Ok(contract_ast_with_pinned(ast, crate_pinned))
}

#[cfg(test)]
fn contract(src: &str) -> Result<String, syn::Error> {
    contract_with_pinned(src, None)
}

#[cfg(test)]
fn contract_in_crate<'a>(src: &str, other_sources: impl IntoIterator<Item = &'a str>) -> Result<String, syn::Error> {
    let crate_pinned = collect_crate_pinned(other_sources)?;
    contract_with_pinned(src, Some(&crate_pinned))
}

/// Maximum directory descent depth under `--crate-dir` (matches `rune-fs-watch`'s `DEFAULT_MAX_FOLLOW_DEPTH`).
const MAX_SIBLING_DIR_DEPTH: usize = 64;

fn collect_sibling_rs_files(root: &Path, edited: Option<&Path>, out: &mut Vec<String>) -> Result<(), String> {
    // The edited file's canonical path, resolved once rather than twice per sibling file.
    let edited = edited.map(|skip| (skip, skip.canonicalize().ok()));
    let mut visited = HashSet::new();
    if let Ok(canon_root) = root.canonicalize() {
        visited.insert(canon_root);
    }
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let entries = std::fs::read_dir(&dir)
            .map_err(|err| format!("read dir {}: {err}", dir.display()))?;
        for entry in entries {
            let entry = entry
                .map_err(|err| format!("read dir entry in {}: {err}", dir.display()))?;
            let ft = entry
                .file_type()
                .map_err(|err| format!("file type for {}: {err}", entry.path().display()))?;
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                let name = entry.file_name();
                if name == "target" || name == ".git" || name == "node_modules" {
                    continue;
                }
                let path = entry.path();
                if depth >= MAX_SIBLING_DIR_DEPTH {
                    return Err(format!(
                        "directory depth limit ({MAX_SIBLING_DIR_DEPTH}) exceeded at {}",
                        path.display()
                    ));
                }
                let canon = path
                    .canonicalize()
                    .map_err(|err| format!("canonicalize {}: {err}", path.display()))?;
                if visited.insert(canon) {
                    stack.push((path, depth + 1));
                }
            } else if ft.is_file() {
                let name = entry.file_name();
                if Path::new(&name).extension().is_none_or(|ext| ext != "rs") {
                    continue;
                }
                let path = entry.path();
                if let Some((skip, skip_canonical)) = edited.as_ref() {
                    let same = path == *skip
                        || skip_canonical.as_ref().is_some_and(|s| path.canonicalize().is_ok_and(|p| p == *s));
                    if same {
                        continue;
                    }
                }
                let text = std::fs::read_to_string(&path)
                    .map_err(|err| format!("read {}: {err}", path.display()))?;
                out.push(text);
            }
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum GuardDecision {
    Compatible,
    EditNotReady(String),
    RestartNeeded(String),
}

fn run_guard(
    before_path: &Path,
    after_path: &Path,
    crate_dir: Option<&Path>,
    edited_path: Option<&Path>,
) -> GuardDecision {
    let before_src = std::fs::read_to_string(before_path).expect("read source");
    let after_src = std::fs::read_to_string(after_path).expect("read source");
    let before_ast = match depth::parse_file_bounded(&before_src) {
        Ok(ast) => ast,
        Err(e) => return GuardDecision::EditNotReady(e.to_string()),
    };
    let after_ast = match depth::parse_file_bounded(&after_src) {
        Ok(ast) => ast,
        Err(e) => return GuardDecision::EditNotReady(e.to_string()),
    };
    let crate_pinned = match crate_dir {
        None => None,
        Some(dir) => {
            let mut sibling_sources = Vec::new();
            let skip = edited_path.or(Some(before_path));
            if let Err(err) = collect_sibling_rs_files(dir, skip, &mut sibling_sources) {
                return GuardDecision::RestartNeeded(format!("failed to scan crate dir: {err}"));
            }
            match collect_crate_pinned(sibling_sources.iter().map(String::as_str)) {
                Ok(pinned) => Some(pinned),
                Err(err) => {
                    return GuardDecision::RestartNeeded(format!(
                        "failed to parse sibling source in crate dir: {err}"
                    ));
                }
            }
        }
    };
    let a = contract_ast_with_pinned(before_ast, crate_pinned.as_ref());
    let b = contract_ast_with_pinned(after_ast, crate_pinned.as_ref());
    if a == b {
        GuardDecision::Compatible
    } else {
        GuardDecision::RestartNeeded(
            "declaration, state schema, signature, startup code or persistent macro changed".to_string(),
        )
    }
}

/// `unexpected argument: {arg}`: out of line, as a well-formed invocation never formats it.
#[cold]
#[inline(never)]
fn unexpected_argument(arg: &str) -> ! {
    panic!("unexpected argument: {arg}")
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    assert!(args.len() >= 2, "rune-dev-guard BEFORE.rs AFTER.rs [--crate-dir DIR [--edited FILE]]");
    let (before_path, after_path) = (&args[0], &args[1]);
    let (mut crate_dir, mut edited_path, mut i) = (None::<PathBuf>, None::<PathBuf>, 2);
    while i < args.len() {
        match args[i].as_str() {
            "--crate-dir" => { i += 1; crate_dir = Some(PathBuf::from(args.get(i).expect("--crate-dir requires a path"))); }
            "--edited" => { i += 1; edited_path = Some(PathBuf::from(args.get(i).expect("--edited requires a path"))); }
            other => unexpected_argument(other),
        }
        i += 1;
    }
    match run_guard(
        Path::new(before_path),
        Path::new(after_path),
        crate_dir.as_deref(),
        edited_path.as_deref(),
    ) {
        GuardDecision::Compatible => {}
        GuardDecision::RestartNeeded(reason) => {
            eprintln!("restart needed: {reason}");
            std::process::exit(3);
        }
        GuardDecision::EditNotReady(e) => {
            eprintln!("edit not ready: {e}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
