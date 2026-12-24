//! Federated vocabulary: wire spellings and stored group forms.

// Rust guideline compliant 2026-07-21

use flakeradar_core::federated::{Groups, LoginMethod};

#[test]
fn login_methods_round_trip_their_wire_spelling() {
    for (method, spelling) in [
        (LoginMethod::Local, "local"),
        (LoginMethod::Federated, "federated"),
    ] {
        assert_eq!(method.as_str(), spelling);
        assert_eq!(method.to_string(), spelling);
        assert_eq!(LoginMethod::from_wire(spelling), Some(method));
    }
    assert_eq!(LoginMethod::from_wire("other"), None);
}

#[test]
fn groups_round_trip_the_stored_form() {
    let known = Groups::Known(vec!["team-a".to_owned(), "team-b".to_owned()]);
    assert_eq!(
        known.as_stored(),
        Some(vec!["team-a".to_owned(), "team-b".to_owned()])
    );
    assert_eq!(Groups::from_stored(known.as_stored()), known);
    assert_eq!(Groups::Unknown.as_stored(), None);
    assert_eq!(Groups::from_stored(None), Groups::Unknown);
    assert_eq!(
        Groups::from_stored(Some(Vec::new())),
        Groups::Known(Vec::new())
    );
}
