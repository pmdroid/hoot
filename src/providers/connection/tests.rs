use super::*;
use crate::tools::issue_key;

#[test]
fn credentials_and_identifiers_are_checked_before_invocation() {
    assert_eq!(
        credentials("reader:writer").unwrap(),
        ("reader", Some("writer"))
    );
    for bad in [":writer", "reader:reader", "reader:", "a:b:c"] {
        assert!(credentials(bad).is_err());
    }
    for bad in [
        "ENG-1/2",
        "ENG-0",
        "ENG--1",
        "ENG-42 OR true",
        "ENG-999999999999",
    ] {
        assert!(issue_key(bad).is_err());
    }
}
