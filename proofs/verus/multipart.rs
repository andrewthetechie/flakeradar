//! Verus proofs for the multipart scanner in multipart.rs.
//!
//! The scanner functions are copies of multipart.rs. The `memchr::memmem::Finder`
//! search is a model `Finder::find` with an assumed specification that matches
//! the library's documentation for a non-empty needle: the first occurrence, or
//! `None` when the needle does not occur (memchr 2.8.4, `memmem/mod.rs:396`). It
//! is the only trusted library rule here. `then_some` and `is_some_and` get
//! assumed specifications; the byte constants are arrays because Verus cannot
//! lower a `&[u8]` constant. Closure contract annotations and the explicit
//! `split_first` binding are normalised by `check_copies.py`.

// Rust guideline compliant 2026-07-21

use vstd::prelude::*;
use vstd::std_specs::ascii::*;

verus! {

pub const CRLF: [u8; 2] = [b'\r', b'\n'];
pub const CLOSING: [u8; 2] = [b'-', b'-'];
pub const TOKEN_CHARS: [u8; 15] = [
    b'!', b'#', b'$', b'%', b'&', b'\'', b'*', b'+', b'-', b'.', b'^', b'_', b'`', b'|', b'~',
];

pub open spec fn is_token_spec(name: Seq<u8>) -> bool {
    name.len() > 0 && forall|i: int| 0 <= i < name.len() ==> {
        u8_is_ascii_alphanumeric(name[i]) || TOKEN_CHARS@.contains(name[i])
    }
}

fn is_token(name: &[u8]) -> (r: bool)
    ensures
        r == is_token_spec(name@),
{
    !name.is_empty()
        && name
            .iter()
            .all(|byte| -> (ok: bool)
                ensures ok == (byte.is_ascii_alphanumeric() || TOKEN_CHARS.contains(byte))
            { byte.is_ascii_alphanumeric() || TOKEN_CHARS.contains(byte) })
}

pub open spec fn split_once_spec(slice: Seq<u8>, byte: u8, r: Option<(&[u8], &[u8])>) -> bool {
    match r {
        Some((head, tail)) => exists|at: int|
            #[trigger] slice[at] == byte
                && 0 <= at < slice.len()
                && forall|j: int| 0 <= j < at ==> slice[j] != byte
                && head@ == slice.subrange(0, at)
                && tail@ == slice.subrange(at + 1, slice.len() as int),
        None => forall|i: int| 0 <= i < slice.len() ==> slice[i] != byte,
    }
}

fn split_once_byte(slice: &[u8], byte: u8) -> (r: Option<(&[u8], &[u8])>)
    ensures
        split_once_spec(slice@, byte, r),
{
    let at = slice.iter().position(|candidate| -> (is_match: bool)
        ensures is_match == (*candidate == byte)
    { *candidate == byte })?;
    proof {
        assert(slice@[at as int] == byte);
        assert(forall|j: int| 0 <= j < at ==> slice@[j] != byte);
    }
    let (head, tail) = slice.split_at(at);
    proof {
        assert(head@ == slice@.subrange(0, at as int));
        assert(tail@ == slice@.subrange(at as int, slice@.len() as int));
        assert(tail@.len() > 0);
        assert(tail@[0] == byte);
    }
    let (first, rest) = tail.split_first()?;
    proof {
        assert(rest@ == slice@.subrange(at as int + 1, slice@.len() as int));
    }
    Some((head, rest))
}

pub open spec fn starts_or_closes_spec(after: Seq<u8>) -> bool {
    (after.len() >= 2 && after[0] == b'\r' && after[1] == b'\n')
        || (after.len() >= 2 && after[0] == b'-' && after[1] == b'-')
}

fn starts_or_closes(after: &[u8]) -> (r: bool)
    ensures
        r == starts_or_closes_spec(after@),
{
    after.starts_with(&CRLF) || after.starts_with(&CLOSING)
}

pub assume_specification<T>[ bool::then_some ](condition: bool, value: T) -> (r: Option<T>)
    ensures
        condition ==> r == Some(value),
        !condition ==> r is None;

pub assume_specification<T, F: FnOnce(T) -> bool>[ <Option<T>>::is_some_and ](
    option: Option<T>,
    f: F,
) -> (r: bool)
    requires
        option is Some ==> f.requires((option->Some_0,)),
    ensures
        option is None ==> !r,
        option is Some ==> f.ensures((option->Some_0,), r);

pub struct Finder {
    pub needle: Vec<u8>,
}

impl Finder {
    /// The first occurrence of the needle, as memchr documents it.
    #[verifier::external_body]
    pub fn find(&self, haystack: &[u8]) -> (r: Option<usize>)
        requires
            self.needle@.len() > 0,
        ensures
            match r {
                Some(i) => i as int + self.needle@.len() <= haystack@.len()
                    && haystack@.subrange(i as int, i as int + self.needle@.len() as int)
                        == self.needle@
                    && (forall|j: int| 0 <= j < i as int
                        ==> #[trigger] haystack@.subrange(j, j + self.needle@.len() as int) != self.needle@),
                None => forall|j: int|
                    0 <= j && j + self.needle@.len() <= haystack@.len()
                        ==> #[trigger] haystack@.subrange(j, j + self.needle@.len() as int) != self.needle@,
            },
    {
        unimplemented!()
    }
}

/// A part ends at `at` when the needle occurs there and is followed by `CRLF`
/// or by the closing dashes. A needle occurrence followed by anything else
/// is data that merely looks like a boundary.
pub open spec fn is_boundary(body: Seq<u8>, needle: Seq<u8>, at: int) -> bool {
    at + needle.len() as int <= body.len() as int
        && body.subrange(at, at + needle.len() as int) == needle
        && starts_or_closes_spec(body.subrange(at + needle.len() as int, body.len() as int))
}

/// A needle occurrence in the suffix of `body` from `at` is an occurrence in
/// `body`, and back.
proof fn lemma_occurrence_in_suffix(body: Seq<u8>, needle: Seq<u8>, at: int, b: int)
    requires
        0 <= at <= b,
        b + needle.len() as int <= body.len() as int,
    ensures
        body.subrange(at, body.len() as int).subrange(b - at, b - at + needle.len() as int) == needle
            <==> body.subrange(b, b + needle.len() as int) == needle,
{
    let suffix = body.subrange(at, body.len() as int);
    let n = needle.len() as int;
    let in_suffix = suffix.subrange(b - at, b - at + n);
    let in_body = body.subrange(b, b + n);
    assert(suffix.len() as int == body.len() as int - at);
    assert(in_suffix.len() as int == n && in_body.len() as int == n);
    assert forall|i: int| 0 <= i < n implies #[trigger] in_suffix[i] == in_body[i] by {
        assert(in_suffix[i] == suffix[b - at + i]);
        assert(suffix[b - at + i] == body[b + i]);
        assert(in_body[i] == body[b + i]);
    }
    assert(in_suffix == in_body);
}

pub open spec fn opening_rule(body: Seq<u8>, delimiter: Seq<u8>, r: Option<usize>) -> bool {
    r is Some
        ==> r->Some_0 as nat <= body.len()
            && r->Some_0 as nat + delimiter.len() <= body.len()
            && body.subrange(r->Some_0 as int, r->Some_0 as int + delimiter.len() as int) == delimiter
}

/// The rule `next_part` answers: the part is the body between the delimiter's
/// `CRLF` and the first boundary after it, and the scan continues after that
/// boundary's own `CRLF`. `None` carries no claim.
pub open spec fn next_part_rule(body: Seq<u8>, delimiter: Seq<u8>, delimiter_at: usize, r: Option<(&[u8], usize)>) -> bool {
    match r {
        Some((part, next_at)) => {
            let part_start: int = delimiter_at as int + delimiter.len() as int
                + CRLF@.len() as int;
            let part_end: int = next_at as int - CRLF@.len() as int;
            let needle = CRLF@ + delimiter;
            &&& delimiter_at < next_at
            &&& next_at <= body.len()
            &&& part_start <= part_end
            &&& part_end + CRLF@.len() as int == next_at as int
            &&& part@ == body.subrange(part_start, part_end)
            &&& is_boundary(body, needle, part_end)
            &&& (forall|b: int| part_start <= b < part_end ==> !is_boundary(body, needle, b))
        }
        None => true,
    }
}

/// The rule `next_end` answers: the first boundary at or after `from`, or
/// `None` when no boundary follows. Nothing that looks like a boundary is
/// skipped, so a part never runs past its end.
pub open spec fn next_end_rule(body: Seq<u8>, needle: Seq<u8>, from: usize, r: Option<usize>) -> bool {
    match r {
        Some(end) => from <= end
            && is_boundary(body, needle, end as int)
            && (forall|b: int| from as int <= b < end as int ==> !is_boundary(body, needle, b)),
        None => forall|b: int| from as int <= b ==> !is_boundary(body, needle, b),
    }
}

pub struct Framing {
    pub delimiter: Vec<u8>,
    pub end_marker: Finder,
}

impl Framing {
    fn opening(&self, body: &[u8]) -> (r: Option<usize>)
        requires
            self.delimiter@.len() > 0,
        ensures
            opening_rule(body@, self.delimiter@, r),
    {
        let skipped = body
            .iter()
            .position(|byte| *byte != b'\r' && *byte != b'\n')
            .unwrap_or(body.len());
        let rest = body.get(skipped..)?;
        if rest.starts_with(&self.delimiter) {
            proof {
                assert(rest@ == body@.subrange(skipped as int, body@.len() as int));
                assert(skipped as int + self.delimiter@.len() as int <= body@.len() as int);
                assert(body@.subrange(skipped as int, skipped as int + self.delimiter@.len() as int) == self.delimiter@);
                assert(opening_rule(body@, self.delimiter@, Some(skipped)));
            }
            return Some(skipped);
        }
        if skipped == 0 {
            return None;
        }
        let at = skipped.checked_add(rest.iter().position(|byte| *byte == b'-')?)?;
        let after = body.get(at..)?;
        let found = after.starts_with(&self.delimiter);
        proof {
            assert(after@ == body@.subrange(at as int, body@.len() as int));
            assert(found ==> at as int + self.delimiter@.len() as int <= body@.len() as int);
            assert(found
                ==> body@.subrange(at as int, at as int + self.delimiter@.len() as int)
                    == self.delimiter@);
            assert(opening_rule(body@, self.delimiter@, if found { Some(at) } else { None }));
        }
        found.then_some(at)
    }

    fn next_part<'a>(&self, body: &'a [u8], delimiter_at: usize) -> (r: Option<(&'a [u8], usize)>)
        requires
            delimiter_at <= body@.len(),
            body@.len() + CRLF@.len() + self.delimiter@.len() <= usize::MAX,
            self.end_marker.needle@ == CRLF@ + self.delimiter@,
        ensures
            next_part_rule(body@, self.delimiter@, delimiter_at, r),
    {
        let data_at = delimiter_at + self.delimiter.len();
        let part_start = data_at + CRLF.len();
        if !body.get(data_at..)?.starts_with(&CRLF) {
            return None;
        }
        let part_end = self.next_end(body, part_start)?;
        proof {
            assert(CRLF@.len() == 2);
            assert(CRLF.len() == CRLF@.len());
            assert(self.delimiter.len() == self.delimiter@.len());
            assert(part_start <= part_end);
            assert(part_end + CRLF@.len() <= body@.len());
            assert(part_end + CRLF.len() == part_end + CRLF@.len());
            assert(delimiter_at < part_end + CRLF.len());
        }
        body.get(part_start..part_end).map(|part| -> (out: (&[u8], usize))
            requires part@ == body@.subrange(part_start as int, part_end as int)
            ensures out.0@ == body@.subrange(part_start as int, part_end as int)
                && out.1 == part_end + CRLF.len()
        { (part, part_end + CRLF.len()) })
    }

    fn next_end(&self, body: &[u8], from: usize) -> (r: Option<usize>)
        requires
            from <= body@.len(),
            self.end_marker.needle@ == CRLF@ + self.delimiter@,
            body@.len() + CRLF@.len() + self.delimiter@.len() <= usize::MAX,
        ensures
            next_end_rule(body@, self.end_marker.needle@, from, r),
    {
        let marker_len = CRLF.len() + self.delimiter.len();
        let mut at = from;
        loop
            invariant
                from <= at <= body@.len(),
                self.end_marker.needle@ == CRLF@ + self.delimiter@,
                body@.len() + CRLF@.len() + self.delimiter@.len() <= usize::MAX,
                marker_len as nat == 2 + self.delimiter@.len(),
                self.end_marker.needle@.len() == marker_len as nat,
                // No boundary starts before `at`.
                forall|b: int| from as int <= b < at as int
                    ==> !is_boundary(body@, self.end_marker.needle@, b),
            decreases body@.len() - at,
        {
            proof {
                // A boundary at or after `at` is a needle occurrence in the suffix from `at`.
                assert forall|b: int|
                    at as int <= b && is_boundary(body@, self.end_marker.needle@, b)
                    implies body@.subrange(at as int, body@.len() as int).subrange(
                        b - at as int,
                        b - at as int + self.end_marker.needle@.len() as int,
                    ) == self.end_marker.needle@ by {
                    assert(b + self.end_marker.needle@.len() <= body@.len());
                    lemma_occurrence_in_suffix(body@, self.end_marker.needle@, at as int, b);
                };
            }
            let end = at + self.end_marker.find(body.get(at..)?)?;
            proof {
                assert(CRLF@.len() == 2);
                assert(CRLF.len() == 2);
                assert(CRLF.len() == CRLF@.len());
                assert(self.delimiter.len() as nat == self.delimiter@.len());
                assert(at <= body@.len());
                assert(end <= body@.len());
                assert(end as nat + marker_len as nat <= body@.len() + 2 + self.delimiter@.len());
                assert(end as nat + marker_len as nat <= usize::MAX);
                assert(end as int + self.end_marker.needle@.len() <= body@.len());
            }
            let after = body.get(end + marker_len..);
            if after.is_some_and(starts_or_closes) {
                proof {
                    assert(after is Some);
                    assert(after->Some_0@ == body@.subrange(end as int + marker_len as int, body@.len() as int));
                    assert(starts_or_closes_spec(after->Some_0@));
                    // The needle occurs at `end`, and nothing before it from `from` is a boundary.
                    assert(body@.subrange(at as int, body@.len() as int).subrange(
                        end as int - at as int,
                        end as int - at as int + self.end_marker.needle@.len() as int,
                    ) == self.end_marker.needle@);
                    lemma_occurrence_in_suffix(body@, self.end_marker.needle@, at as int, end as int);
                    assert(body@.subrange(end as int, end as int + self.end_marker.needle@.len() as int)
                        == self.end_marker.needle@);
                    assert forall|b: int| from as int <= b < end as int
                        implies #[trigger] is_boundary(body@, self.end_marker.needle@, b) == false by {
                        if b >= at as int {
                            lemma_occurrence_in_suffix(body@, self.end_marker.needle@, at as int, b);
                            assert(body@.subrange(at as int, body@.len() as int).subrange(
                                b - at as int,
                                b - at as int + self.end_marker.needle@.len() as int,
                            ) != self.end_marker.needle@);
                        }
                    };
                }
                return Some(end);
            }
            at = end + 1;
            proof {
                // The needle at `end` is no boundary: it runs past the end, or `CRLF`
                // or the dashes do not follow it.
                if after is Some {
                    assert(after->Some_0@ == body@.subrange(end as int + marker_len as int, body@.len() as int));
                    assert(!starts_or_closes_spec(after->Some_0@));
                } else {
                    assert(end as int + marker_len as int > body@.len() as int);
                }
                assert(end as int + 1 <= body@.len() as int);
                assert forall|b: int| from as int <= b < at as int
                    implies #[trigger] is_boundary(body@, self.end_marker.needle@, b) == false by {
                    if b < end as int {
                        // b < end: an occurrence there would contradict the first-occurrence result.
                        if b >= at as int {
                            lemma_occurrence_in_suffix(body@, self.end_marker.needle@, at as int, b);
                        }
                    }
                };
            }
        }
    }
}

} // verus!
