//! [`region`] and [`region_with`]: subtrees keyed by their [`Tracked`](crate::Tracked) and `Cx`
//! reads, with debug stale-region checking.

#[cfg(debug_assertions)]
use std::cell::RefCell;
use std::hash::Hash;

use crate::El;

use super::key::{IntoMemoKey, MemoKeySlot};
use super::{hash_of, memo_inner};

/// The version every [`region`] passes: a region's reads are its version.
const REGION: u64 = 0x7265_6769_6f6e_0001;

/// The subtree `build` returns, keyed `id`, built again only when something it read changed:
/// a [`Tracked`](crate::Tracked) value it read was written, a `Cx` layout or caret read it made
/// moved, or the window's environment changed. Otherwise `build` isn't called and the previous
/// subtree is reused whole, as a [`memo`](super::memo)'s is, with the same node ids and state.
///
/// A region must read the state it shows through `Tracked` values: anything else it reads (a
/// plain field, a global, a `Cell`) can change without it noticing. When debug verification is
/// enabled (`RUNE_VERIFY_REGION`, `RUNE_VERIFY_MEMO`, `RUNE_MEMO_AUDIT`, [`set_verify_mode`](super::set_verify_mode),
/// or `Runtime::verify_memos`), debug builds rebuild reused regions and print the first element
/// that differs, naming the region.
///
/// An enclosing region rebuilds whenever a descendant region's reads change, visiting its direct
/// children in linear time. For containers with thousands of rows, prefer
/// [`El::virtual_rows`](crate::El::virtual_rows) with a `region` or `memo` per mounted row.
#[inline]
#[cfg_attr(debug_assertions, track_caller)]
pub fn region(id: impl IntoMemoKey, build: impl FnOnce() -> El) -> El {
    region_with(id, (), build)
}

/// [`region`] that also rebuilds when `inputs` change: values the closure uses that aren't
/// [`Tracked`](crate::Tracked) or read inside it, such as a palette or a size computed by the
/// caller. Debug reuse verification is opt-in, matching [`region`] (`RUNE_VERIFY_REGION`,
/// `RUNE_VERIFY_MEMO`, `RUNE_MEMO_AUDIT`, [`set_verify_mode`](super::set_verify_mode), or
/// `Runtime::verify_memos`).
#[inline]
#[cfg_attr(debug_assertions, track_caller)]
pub fn region_with(id: impl IntoMemoKey, inputs: impl Hash, build: impl FnOnce() -> El) -> El {
    let mut key = Some(id);
    let mut build = Some(build);
    region_inner(&mut key, hash_of(&(REGION, inputs)), &mut || {
        build.take().expect("a region builds once")()
    })
}

#[inline(never)]
#[cfg_attr(debug_assertions, track_caller)]
fn region_inner(key: &mut dyn MemoKeySlot, version: u64, build: &mut dyn FnMut() -> El) -> El {
    #[cfg(not(debug_assertions))]
    {
        memo_inner(key, version, true, build)
    }
    #[cfg(debug_assertions)]
    {
        let mut called = false;
        let el = memo_inner(key, version, true, &mut || {
            called = true;
            build()
        });
        // Reused: only rebuild and compare when opt-in debug verification is enabled.
        if !called && super::verify::should_verify_region_hit().is_some() {
            let check = key.as_str();
            // memo_inner keys the cached root; compare the fresh tree with that same key.
            let fresh = {
                let _verify = Verification::enter();
                let _probe = super::verify::enter_probe(check);
                build().key(check)
            };
            let (mut a, mut b) = (Vec::new(), Vec::new());
            print_el(&el, "", &mut a);
            print_el(&fresh, "", &mut b);
            if let Some(i) = (0..a.len().max(b.len())).find(|&i| a.get(i) != b.get(i)) {
                REGION_WARNINGS.with_borrow_mut(|w| {
                    // One prefix for the whole scan, not one `format!` per earlier warning.
                    let prefix = format!("rune: region {check:?} ");
                    if w.iter().any(|x: &String| x.starts_with(&prefix)) { return; }
                    let warning = format!(
                        "{prefix}was reused, but building it again gives something else at element {i}: \
                         reused {:?}, built {:?}. It reads state that isn't Tracked.",
                        a.get(i).map_or("(none)", String::as_str), b.get(i).map_or("(none)", String::as_str));
                    eprintln!("{warning}");
                    w.push(warning);
                });
            }
        }
        el
    }
}

#[cfg(debug_assertions)]
rune_core::tls::thread_local! {
    static REGION_WARNINGS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// The stale-region warnings previously recorded on this thread while debug verification was
/// enabled (`region` / `region_with`); disabling verification stops recording new warnings without
/// clearing earlier ones. Always empty in release builds (without `debug_assertions`).
pub fn region_warnings() -> Vec<String> {
    #[cfg(debug_assertions)]
    { REGION_WARNINGS.with_borrow(Clone::clone) }
    #[cfg(not(debug_assertions))]
    { Vec::new() }
}

/// One line per element of `el`'s subtree, in order: its place, role, style, visuals and text,
/// without its handlers. What a region's debug check compares.
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn print_el(el: &El, parent: &str, out: &mut Vec<String>) {
    let path = [parent, "/", el.key.as_deref().unwrap_or("#")].concat();
    let text = el.text.as_deref().map(|t| {
        let input = el.cold.get().and_then(|c| c.input.as_deref());
        // `Built::new` eagerly folds eligible pending isolates into `content` and remaps byte
        // ranges; unseal a local copy so reused and freshly built trees compare in the same
        // authored coordinates without equating `.isolate()` to literal bidi marks.
        let unsealed = (!t.redacted && input.is_none() && t.flags.has_sealed_isolates()).then(|| {
            let mut copy = t.clone();
            copy.unseal_isolates();
            copy
        });
        let t = unsealed.as_ref().unwrap_or(t);
        let content = if t.redacted { "[redacted]" } else { t.display_str(input) };
        let isolates = t.cold.get().map_or(&[][..], |c| c.isolates_slice());
        let (color, size, weight, n_spans) = (t.color, t.style.size, t.style.weight, t.spans.len());
        match (t.redacted, t.spans.is_empty(), isolates.is_empty()) {
            (true, _, true) | (false, true, true) => {
                format!("{content:?} {color:?} {size}/{weight} {n_spans} spans")
            }
            (true, _, false) => {
                format!("{content:?} {color:?} {size}/{weight} {n_spans} spans {} isolates", isolates.len())
            }
            (false, false, true) => {
                format!("{content:?} {color:?} {size}/{weight} {n_spans} spans {:?}", t.spans)
            }
            (false, true, false) => {
                format!("{content:?} {color:?} {size}/{weight} {n_spans} spans isolates {isolates:?}")
            }
            (false, false, false) => {
                format!("{content:?} {color:?} {size}/{weight} {n_spans} spans {:?} isolates {isolates:?}", t.spans)
            }
        }
    });
    out.push(format!("{path} {} {:?} {:?} {:?}", el.role_name(), el.style, el.vis, text));
    for child in el.all_children() {
        print_el(child, &path, out);
    }
}

#[cfg(debug_assertions)]
#[doc(hidden)] pub struct Verification {
    previous: Option<bool>,
    _paused: crate::tracked::Paused,
}

#[cfg(debug_assertions)]
impl Verification {
    #[doc(hidden)] pub fn enter() -> Self {
        let previous = super::SCOPES.with_borrow_mut(|scopes| {
            scopes.last_mut().map(|s| std::mem::replace(&mut s.verifying, true))
        });
        Self { previous, _paused: crate::tracked::Paused::new() }
    }
}

#[cfg(debug_assertions)]
impl Drop for Verification {
    fn drop(&mut self) {
        if let Some(previous) = self.previous {
            super::SCOPES.with_borrow_mut(|scopes| {
                if let Some(s) = scopes.last_mut() { s.verifying = previous; }
            });
        }
    }
}
