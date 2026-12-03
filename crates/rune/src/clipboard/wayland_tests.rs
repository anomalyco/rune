use std::path::PathBuf;

use super::super::offer::{
    MIME_TEXT_PLAIN, MIME_TEXT_UTF8, SelectionKind, match_mime, uri_list_from_paths,
};
use super::wire::OfferTable;

#[test]
fn uri_list_round_trips_through_the_drop_parser() {
    let paths = vec![PathBuf::from("/tmp/My Export 录.csv"), PathBuf::from("/home/a/100%#?.txt")];
    let list = uri_list_from_paths(&paths);
    assert_eq!(
        std::str::from_utf8(&list).unwrap(),
        "file:///tmp/My%20Export%20%E5%BD%95.csv\r\nfile:///home/a/100%25%23%3F.txt\r\n"
    );
    assert_eq!(crate::platform::wayland::drop::machine::parse_uri_list(&list), paths);
}

#[test]
fn data_control_retains_primary_selection_offer_independently_of_clipboard() {
    let mut table: OfferTable<&'static str> = OfferTable::new();
    table.add_seat(1);

    // Peer advertises CLIPBOARD offer (pid 10) and PRIMARY offer (pid 20).
    table.register_offer(10, "clip-offer");
    table.offer_mime(10, MIME_TEXT_UTF8.to_owned());
    assert!(table.set_seat_offer(1, SelectionKind::Clipboard, Some((10, "clip-offer"))).is_empty());

    table.register_offer(20, "primary-offer");
    table.offer_mime(20, "text/plain; charset=utf-8".to_owned());
    table.offer_mime(20, "application/x-term".to_owned());
    assert!(table.set_seat_offer(1, SelectionKind::Primary, Some((20, "primary-offer"))).is_empty());

    // Both offers stay live and match their own advertised MIME types.
    let (clip, clip_mimes) = table.current_offer(SelectionKind::Clipboard).expect("clipboard offer");
    assert_eq!(*clip, "clip-offer");
    assert_eq!(match_mime(clip_mimes, MIME_TEXT_UTF8), Some(MIME_TEXT_UTF8));

    let (pri, pri_mimes) = table.current_offer(SelectionKind::Primary).expect("primary offer");
    assert_eq!(*pri, "primary-offer");
    assert_eq!(match_mime(pri_mimes, MIME_TEXT_UTF8), Some("text/plain; charset=utf-8"));
    assert_eq!(match_mime(pri_mimes, MIME_TEXT_PLAIN), Some("text/plain; charset=utf-8"));
    assert_eq!(match_mime(pri_mimes, "application/x-term"), Some("application/x-term"));
    assert_eq!(match_mime(pri_mimes, "image/png"), None);

    // Replacing PRIMARY destroys only the old primary offer, leaving CLIPBOARD intact.
    table.register_offer(21, "primary-offer-2");
    table.offer_mime(21, MIME_TEXT_PLAIN.to_owned());
    let destroyed = table.set_seat_offer(1, SelectionKind::Primary, Some((21, "primary-offer-2")));
    assert_eq!(destroyed, vec!["primary-offer"]);
    assert_eq!(table.current_offer(SelectionKind::Clipboard).map(|(o, _)| *o), Some("clip-offer"));
    assert_eq!(table.current_offer(SelectionKind::Primary).map(|(o, _)| *o), Some("primary-offer-2"));

    // Clearing PRIMARY destroys the current primary offer without touching CLIPBOARD.
    assert_eq!(table.set_seat_offer(1, SelectionKind::Primary, None), vec!["primary-offer-2"]);
    assert!(table.current_offer(SelectionKind::Primary).is_none());
    assert_eq!(table.current_offer(SelectionKind::Clipboard).map(|(o, _)| *o), Some("clip-offer"));

    // Removing the seat cleans up remaining unreferenced offers.
    assert_eq!(table.remove_seat(1), vec!["clip-offer"]);
    assert!(table.current_offer(SelectionKind::Clipboard).is_none());
}

#[test]
fn data_control_preserves_primary_offer_while_another_seat_references_it() {
    let mut table: OfferTable<&'static str> = OfferTable::new();
    table.add_seat(1);
    table.add_seat(2);
    table.register_offer(30, "shared-primary");
    table.offer_mime(30, MIME_TEXT_UTF8.to_owned());
    assert!(table.set_seat_offer(1, SelectionKind::Primary, Some((30, "shared-primary"))).is_empty());
    assert!(table.set_seat_offer(2, SelectionKind::Primary, Some((30, "shared-primary"))).is_empty());

    assert!(table.remove_seat(1).is_empty(), "seat 2 still holds offer 30");
    assert_eq!(table.current_offer(SelectionKind::Primary).map(|(o, _)| *o), Some("shared-primary"));
    assert_eq!(table.remove_seat(2), vec!["shared-primary"]);
}
