// Rust guideline compliant 2026-07-21

//! Kani proof harnesses for the pure escape helpers in `app`.

use super::hex_digit;

#[kani::proof]
#[kani::unwind(2)]
fn hex_digit_accepts_exactly_the_ascii_hex_digits() {
    let byte: u8 = kani::any();
    let expected = match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    };
    assert_eq!(hex_digit(byte), expected);
    if let Some(digit) = hex_digit(byte) {
        assert!(digit < 16);
    }
    kani::cover!(hex_digit(byte) == Some(15));
    kani::cover!(hex_digit(byte).is_none());
}
