//! Verus proof for the truncation rule in text.rs `cap`.
//!
//! The rule is stated over a sequence of characters, because Verus has no
//! specification connecting a `String` built by `collect` to its characters.
//! `String` here is `Vec<char>`, `chars()` returns a `Vec<char>` iterator with
//! the slice's characters, and `push_str` appends a fixed 13-character array.
//! The executable `cap` body is the same token sequence as text.rs `cap`.

// Rust guideline compliant 2026-07-21

use vstd::prelude::*;
use vstd::std_specs::iter::*;

verus! {

/// The string model: a vector of characters.
pub type String = Vec<char>;

/// The marker in text.rs, as characters.
pub const TRUNCATION_MARKER: [char; 13] = [
    '\n', '…', '[', 't', 'r', 'u', 'n', 'c', 'a', 't', 'e', 'd', ']',
];

/// The character iterator `chars()` builds for a slice of characters.
pub trait CharsExt {
    /// The characters of this slice, from the first to the last.
    fn chars(&self) -> std::vec::IntoIter<char>;
}

impl CharsExt for [char] {
    fn chars(&self) -> (r: std::vec::IntoIter<char>)
        ensures
            IteratorSpec::remaining(&r) == self@,
            IteratorSpec::remaining(&r).len() <= usize::MAX,
            IteratorSpec::decrease(&r) is Some,
    {
        let mut out: Vec<char> = Vec::new();
        let mut i = 0;
        while i < self.len()
            invariant
                i <= self.len(),
                out@ == self@.subrange(0, i as int),
            decreases self.len() - i,
        {
            out.push(self[i]);
            i += 1;
        }
        out.into_iter()
    }
}

// Verus has no specification for slice `to_owned`; this is the standard
// library behavior (a fresh copy of the same characters).
pub assume_specification<T: Clone>[ <[T] as std::borrow::ToOwned>::to_owned ](
    s: &[T],
) -> (r: Vec<T>)
    ensures
        s@ == r@;

/// Appends the marker characters to a capped value.
pub trait PushStrExt {
    fn push_str(&mut self, other: [char; 13]);
}

impl PushStrExt for Vec<char> {
    fn push_str(&mut self, other: [char; 13])
        ensures
            final(self)@ == old(self)@ + other@,
    {
        let mut i = 0;
        while i < other.len()
            invariant
                i <= other.len(),
                self@ == old(self)@ + other@.subrange(0, i as int),
            decreases other.len() - i,
        {
            self.push(other[i]);
            i += 1;
        }
    }
}

/// The truncated character sequence.
///
/// At or under `limit` characters, the input is unchanged. Otherwise the
/// marker is reserved inside `limit` when it fits, and kept whole when it does
/// not. The `else 0` branch is the defect of the product function: a limit
/// shorter than the marker yields the marker alone, which is longer than the
/// limit. `cap` below states that behavior exactly; `cap_fits` proves the
/// intended rule for a limit that holds the marker.
pub open spec fn cap_spec(text: Seq<char>, limit: usize) -> Seq<char> {
    let marker_len = TRUNCATION_MARKER@.len();
    if text.len() <= limit as nat {
        text
    } else {
        let keep = if limit as nat >= marker_len {
            (limit as nat) - marker_len
        } else {
            0
        };
        text.subrange(0, keep as int) + TRUNCATION_MARKER@
    }
}

/// The number of characters `cap` returns for `text_len` characters.
pub open spec fn capped_len(text_len: nat, limit: usize) -> nat {
    if text_len <= limit as nat {
        text_len
    } else if limit as nat >= TRUNCATION_MARKER@.len() {
        limit as nat
    } else {
        TRUNCATION_MARKER@.len()
    }
}

/// Truncates `text` to `limit` code points, ending with the marker.
pub fn cap(text: &[char], limit: usize) -> (r: String)
    ensures
        r@ == cap_spec(text@, limit),
        r@.len() == capped_len(text@.len(), limit),
        r@.len() <= limit as nat || r@.len() == TRUNCATION_MARKER@.len(),
{
    let marker_len = TRUNCATION_MARKER.chars().count();
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let keep = limit.saturating_sub(marker_len);
    let mut capped: String = text.chars().take(keep).collect();
    capped.push_str(TRUNCATION_MARKER);
    capped
}

/// `cap` for a `limit` that holds the marker, which every caller passes.
///
/// The rule the callers rely on: the result is never longer than `limit`, is
/// the input itself when the input fits, and otherwise is exactly `limit`
/// characters ending with the marker. The precondition excludes the `else 0`
/// branch of `cap_spec`; the callers pass `MESSAGE_MAX = 2000` and
/// `DETAILS_MAX = 16384` (crates/flakeradar-core/src/parsing.rs:47, 57).
pub fn cap_fits(text: &[char], limit: usize) -> (r: String)
    requires
        TRUNCATION_MARKER@.len() <= limit as nat,
    ensures
        r@ == cap_spec(text@, limit),
        r@.len() <= limit as nat,
        text@.len() <= limit as nat ==> r@ == text@,
        text@.len() > limit as nat
            ==> r@.len() == limit as nat
                && r@.subrange(r@.len() - TRUNCATION_MARKER@.len(), r@.len() as int) == TRUNCATION_MARKER@,
{
    let marker_len = TRUNCATION_MARKER.chars().count();
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let keep = limit.saturating_sub(marker_len);
    let mut capped: String = text.chars().take(keep).collect();
    capped.push_str(TRUNCATION_MARKER);
    capped
}

} // verus!
