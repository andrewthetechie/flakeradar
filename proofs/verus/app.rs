//! Verus proofs for the byte and path rules in the server's app.rs.
//!
//! `percent_decode` is the copy of app.rs over `&str` bytes; `String::from_utf8`
//! is assumed to return Ok exactly for valid UTF-8 and decode the bytes. The
//! string length bound `raw.spec_bytes().len() <= usize::MAX - 2` keeps the
//! `index + 2` arithmetic from overflowing. `is_inside_root` and
//! `leaves_origin` call byte-slice models (`inside_root_bytes` and
//! `leaves_origin_bytes`); `check_copies.py` rewrites their bodies to the
//! source string body tokens.

// Rust guideline compliant 2026-07-21

use vstd::prelude::*;
use vstd::utf8::*;
use vstd::string::StringSliceAdditionalSpecFns;

verus! {

#[verifier::external_type_specification]
#[verifier::external_body]
pub struct ExFromUtf8Error(std::string::FromUtf8Error);

pub assume_specification[ String::from_utf8 ](bytes: Vec<u8>) -> (r: Result<String, std::string::FromUtf8Error>)
    ensures
        valid_utf8(bytes@) <==> r is Ok,
        r is Ok ==> r->Ok_0@ == decode_utf8(bytes@);

pub open spec fn is_hex_digit(byte: u8) -> bool {
    (b'0' <= byte && byte <= b'9')
        || (b'a' <= byte && byte <= b'f')
        || (b'A' <= byte && byte <= b'F')
}

pub open spec fn hex_value(byte: u8) -> nat
    recommends is_hex_digit(byte),
{
    if b'0' <= byte && byte <= b'9' {
        (byte - b'0') as nat
    } else if b'a' <= byte && byte <= b'f' {
        (byte - b'a') as nat + 10
    } else {
        (byte - b'A') as nat + 10
    }
}

pub open spec fn decoded_from(raw: Seq<u8>, index: int) -> Seq<u8>
    decreases raw.len() - index
{
    if index >= raw.len() {
        Seq::empty()
    } else if raw[index] == b'%'
        && index + 2 < raw.len()
        && is_hex_digit(raw[index + 1])
        && is_hex_digit(raw[index + 2]) {
        let byte = (hex_value(raw[index + 1]) * 16 + hex_value(raw[index + 2])) as u8;
        seq![byte] + decoded_from(raw, index + 3)
    } else {
        seq![raw[index]] + decoded_from(raw, index + 1)
    }
}

pub open spec fn percent_decode_bytes(raw: Seq<u8>) -> Seq<u8> {
    decoded_from(raw, 0)
}

fn hex_digit(byte: u8) -> (r: Option<u8>)
    ensures
        r is Some ==> is_hex_digit(byte) && r->Some_0 as nat == hex_value(byte) && r->Some_0 < 16,
        r is None ==> !is_hex_digit(byte),
{
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub fn percent_decode(raw: &str) -> (result: Option<String>)
    requires
        raw.spec_bytes().len() <= usize::MAX - 2,
    ensures
        result is Some ==> valid_utf8(percent_decode_bytes(raw.spec_bytes()))
            && result->Some_0@ == decode_utf8(percent_decode_bytes(raw.spec_bytes())),
        result is None ==> !valid_utf8(percent_decode_bytes(raw.spec_bytes())),
{
    let input = raw.as_bytes();
    let mut decoded = Vec::with_capacity(input.len());
    let mut index = 0;
    while let Some(&byte) = input.get(index)
        invariant
            index <= input.len(),
            input.len() <= usize::MAX - 2,
            input@ == raw.spec_bytes(),
            decoded@ + decoded_from(input@, index as int) == percent_decode_bytes(input@),
        ensures
            index == input.len(),
        decreases input.len() - index,
    {
        if byte == b'%' {
            let high = input.get(index + 1).copied().and_then(hex_digit);
            let low = input.get(index + 2).copied().and_then(hex_digit);
            if let (Some(high), Some(low)) = (high, low) {
                decoded.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        decoded.push(byte);
        index += 1;
    }
    proof {
        assert(input.len() <= usize::MAX - 2);
        assert(index == input.len());
        assert(decoded_from(input@, index as int) =~= Seq::empty());
        assert(decoded@ =~= percent_decode_bytes(input@));
    }
    String::from_utf8(decoded).ok()
}


pub open spec fn has_forbidden_byte(path: Seq<u8>) -> bool {
    exists|i: int| 0 <= i < path.len() && (path[i] == b'\\' || path[i] == 0)
}

pub open spec fn has_dotdot_segment(path: Seq<u8>) -> bool {
    exists|i: int|
        0 <= i && i + 2 <= path.len()
            && path[i] == b'.'
            && #[trigger] path[i + 1] == b'.'
            && (i == 0 || path[i - 1] == b'/')
            && (i + 2 == path.len() || path[i + 2] == b'/')
}

pub open spec fn is_inside_root_spec(path: Seq<u8>) -> bool {
    !has_forbidden_byte(path) && !has_dotdot_segment(path)
}

pub open spec fn leaves_origin_spec(path: Seq<u8>) -> bool {
    path.len() >= 2 && path[0] == b'/' && (path[1] == b'/' || path[1] == b'\\')
}

fn inside_root_bytes(path: &[u8]) -> (r: bool)
    requires
        path@.len() <= usize::MAX - 2,
    ensures
        r == is_inside_root_spec(path@),
{
    let mut i = 0;
    while i < path.len()
        invariant
            i <= path.len(),
            forall|j: int| 0 <= j < i ==> path@[j] != b'\\' && path@[j] != 0,
        decreases path.len() - i,
    {
        if path[i] == b'\\' || path[i] == 0 {
            proof {
                assert(has_forbidden_byte(path@));
            }
            return false;
        }
        i += 1;
    }
    proof {
        assert(path.len() <= usize::MAX - 2);
    }
    let mut i = 0;
    while i + 2 <= path.len()
        invariant
            i <= path.len(),
            path.len() <= usize::MAX - 2,
            forall|j: int|
                0 <= j < i && j + 2 <= path@.len() && path@[j] == b'.'
                    && #[trigger] path@[j + 1] == b'.'
                    && (j == 0 || path@[j - 1] == b'/')
                    && (j + 2 == path@.len() || path@[j + 2] == b'/') ==> false,
        decreases path.len() - i,
    {
        if path[i] == b'.' && path[i + 1] == b'.' && (i == 0 || path[i - 1] == b'/')
            && (i + 2 == path.len() || path[i + 2] == b'/') {
            proof {
                assert(has_dotdot_segment(path@));
            }
            return false;
        }
        i += 1;
    }
    proof {
        assert(!has_forbidden_byte(path@));
        assert(!has_dotdot_segment(path@));
    }
    true
}

fn leaves_origin_bytes(path: &[u8]) -> (r: bool)
    ensures
        r == leaves_origin_spec(path@),
{
    if path.len() < 2 {
        return false;
    }
    path[0] == b'/' && (path[1] == b'/' || path[1] == b'\\')
}

fn leaves_origin(path: &str) -> (r: bool)
    ensures
        r == leaves_origin_spec(path.spec_bytes()),
{
    leaves_origin_bytes(path.as_bytes())
}

fn is_inside_root(path: &str) -> (r: bool)
    requires
        path.spec_bytes().len() <= usize::MAX - 2,
    ensures
        r == is_inside_root_spec(path.spec_bytes()),
{
    inside_root_bytes(path.as_bytes())
}

/// `is_inside_root` does not refuse an absolute path: `/etc` passes. No file
/// outside the frontend can be read that way because `AssetSource::get`
/// (crates/flakeradar/src/assets.rs:116) looks a name up in the embedded
/// directory table and never joins a filesystem path.
proof fn absolute_path_is_accepted()
    ensures
        is_inside_root_spec(seq![b'/', b'e', b't', b'c']),
{}

/// The bytes a browser removes from a URL before it resolves it: tab, line feed, carriage feed.
pub open spec fn is_stripped(byte: u8) -> bool {
    byte == 9 || byte == 10 || byte == 13
}

/// The target as a browser reads it under `http` or `https`: the removed bytes
/// gone, and every backslash a slash.
pub open spec fn browser_path_from(target: Seq<u8>, i: int) -> Seq<u8>
    decreases target.len() - i,
{
    if i >= target.len() as int {
        Seq::empty()
    } else if is_stripped(target[i]) {
        browser_path_from(target, i + 1)
    } else {
        seq![if target[i] == b'\\' { b'/' } else { target[i] }] + browser_path_from(target, i + 1)
    }
}

/// A browser resolves the target to another host: after its reading the target
/// is scheme-relative, `//host`.
pub open spec fn other_host(target: Seq<u8>) -> bool {
    let read = browser_path_from(target, 0);
    read.len() >= 2 && read[0] == b'/' && read[1] == b'/'
}

/// For a target that holds no removed byte, `leaves_origin` refuses exactly
/// the targets a browser resolves to another host.
proof fn leaves_origin_sufficient(target: Seq<u8>)
    requires
        target.len() >= 2,
        target[0] == b'/',
        forall|i: int| 0 <= i < target.len() as int ==> !is_stripped(target[i]),
    ensures
        other_host(target) <==> leaves_origin_spec(target),
{
    let second = seq![if target[1] == b'\\' { b'/' } else { target[1] }];
    assert(browser_path_from(target, 0) == seq![b'/'] + browser_path_from(target, 1));
    assert(browser_path_from(target, 1) == second + browser_path_from(target, 2));
    let read = browser_path_from(target, 0);
    assert(read == seq![b'/'] + second + browser_path_from(target, 2));
    assert(read.len() >= 2);
    assert(read[0] == b'/');
    assert(read[1] == (if target[1] == b'\\' { b'/' } else { target[1] }));
}

/// A removed byte inside the target defeats the check, so the rule needs its
/// precondition. The URI parser supplies it: `http` marks tab, line feed,
/// carriage feed and backslash invalid in a request target (`URI_CHARS`).
proof fn stripped_byte_defeats_check()
    ensures
        !leaves_origin_spec(seq![b'/', 9, b'/', b'h']),
        other_host(seq![b'/', 9, b'/', b'h']),
{
    let target = seq![b'/', 9, b'/', b'h'];
    assert(browser_path_from(target, 4) == Seq::empty());
    assert(browser_path_from(target, 3) == seq![b'h']);
    assert(browser_path_from(target, 2) == seq![b'/'] + seq![b'h']);
    assert(browser_path_from(target, 1) == seq![b'/'] + seq![b'h']);
    assert(browser_path_from(target, 0) == seq![b'/'] + seq![b'/'] + seq![b'h']);
    assert(browser_path_from(target, 0)[1] == b'/');
}

/// Percent decoding copies a byte that starts no escape, so a path that starts
/// with a slash keeps its first two bytes when the second is `/` or `\`.
proof fn lemma_decode_keeps_prefix(raw: Seq<u8>)
    requires
        raw.len() >= 2,
        raw[0] == b'/',
        raw[1] != b'%',
    ensures
        percent_decode_bytes(raw).len() >= 2,
        percent_decode_bytes(raw)[0] == b'/',
        percent_decode_bytes(raw)[1] == raw[1],
{
    assert(decoded_from(raw, 0) == seq![raw[0]] + decoded_from(raw, 1));
    assert(decoded_from(raw, 1) == seq![raw[1]] + decoded_from(raw, 2));
    assert(decoded_from(raw, 1).len() >= 1);
}

/// The redirect rule. For a request path without a removed byte, a browser
/// resolves the raw target to another host only when `leaves_origin` refuses
/// the decoded path, which `without_trailing_slash` (app.rs:666) checks before
/// it answers with the raw target.
proof fn redirect_stays_in_origin(raw: Seq<u8>)
    requires
        raw.len() >= 2,
        raw[0] == b'/',
        forall|i: int| 0 <= i < raw.len() as int ==> !is_stripped(raw[i]),
    ensures
        !leaves_origin_spec(percent_decode_bytes(raw)) ==> !other_host(raw),
{
    if other_host(raw) {
        leaves_origin_sufficient(raw);
        lemma_decode_keeps_prefix(raw);
    }
}

} // verus!
