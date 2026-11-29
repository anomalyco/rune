//! `merge` with the cold box: Txs that asked nothing cold stay unboxed, and each cold request
//! keeps its own folding rule.

use super::merge;
use crate::Tx;
use crate::el::{FocusAsk, Shell};

#[test]
fn merging_txs_without_cold_requests_boxes_nothing() {
    let mut base = Tx::default();
    let mut later = Tx::default();
    later.instant();
    later.scroll_to_bottom("list");
    merge(&mut base, later);
    assert!(base.cold.is_none());
    assert!(base.commit.snaps());
    assert_eq!(base.scroll_bottom.len(), 1);
}

#[test]
fn merging_keeps_each_cold_request_rule() {
    let mut base = Tx::default();
    base.set_title("first");
    base.close_window();
    base.send_key(crate::KeyEvent { key: crate::Key::Tab, mods: crate::Mods::default() });
    base.focus("a", false);
    let _ = base.copy_secret("secret text", std::time::Duration::from_secs(30));

    let mut later = Tx::default();
    later.quit();
    later.send_key(crate::KeyEvent { key: crate::Key::Escape, mods: crate::Mods::default() });
    later.return_focus("b", true);
    later.clear_secret_clipboard();
    merge(&mut base, later);

    let cold = base.cold().expect("boxed");
    assert_eq!(cold.title.as_deref(), Some("first"), "an unset title keeps the earlier one");
    assert_eq!(cold.shell, Some(Shell::Quit), "the later shell variant wins");
    assert_eq!(cold.keys.iter().map(|k| k.key.clone()).collect::<Vec<_>>(), [crate::Key::Tab, crate::Key::Escape]);
    assert_eq!(cold.focus_to, Some(("b".into(), true, FocusAsk::Return)), "a later focus ask replaces the earlier one");
    assert!(cold.copy.is_none(), "a later secret clear drops the earlier secret copy");
    assert!(cold.clear_secret);

    // Into a base with nothing cold, a later handler's requests arrive whole.
    let mut empty = Tx::default();
    let mut one = Tx::default();
    one.set_title("only");
    one.quit();
    merge(&mut empty, one);
    let cold = empty.cold().expect("boxed by the merge");
    assert_eq!((cold.title.as_deref(), cold.shell), (Some("only"), Some(Shell::Quit)));
}
