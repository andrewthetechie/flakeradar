// Rust guideline compliant 2026-07-21

//! Kani harnesses for the newtype constructors and predicates.

use super::{Score, is_lowercase_hex};

/// The hex predicate accepts exactly the lowercase hex digits.
#[kani::proof]
#[kani::unwind(1)]
fn hex_predicate_accepts_exactly_lowercase_hex() {
    let byte: u8 = kani::any();
    let expected = matches!(byte, b'0'..=b'9' | b'a'..=b'f');
    assert_eq!(is_lowercase_hex(byte), expected);
    kani::cover!(is_lowercase_hex(b'0'));
    kani::cover!(is_lowercase_hex(b'f'));
    kani::cover!(!is_lowercase_hex(b'A'));
    kani::cover!(!is_lowercase_hex(b'g'));
}

/// Score::new accepts exactly finite numbers from 0 to 1.
#[kani::proof]
#[kani::unwind(1)]
fn score_accepts_exactly_the_unit_interval() {
    let value: f64 = kani::any();
    let accepted = value.is_finite() && (0.0..=1.0).contains(&value);
    match Score::new(value) {
        Ok(score) => {
            assert!(accepted);
            assert_eq!(score.as_f64().to_bits(), value.to_bits());
        }
        Err(_) => assert!(!accepted),
    }
    kani::cover!(Score::new(0.0).is_ok());
    kani::cover!(Score::new(1.0).is_ok());
    kani::cover!(Score::new(-0.5).is_err());
    kani::cover!(Score::new(f64::NAN).is_err());
    kani::cover!(Score::new(f64::INFINITY).is_err());
}
